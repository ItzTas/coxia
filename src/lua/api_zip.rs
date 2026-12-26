use std::fs::{File, OpenOptions, Permissions};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use mlua::{Lua, Table};
use zip::ZipArchive;

use super::api_fs::checked_path;
use super::require_running;

const DIR_MODE: u32 = 0o755;
const FILE_MODE: u32 = 0o644;

struct Entry {
    index: usize,
    path: PathBuf,
    dir: bool,
}

fn open(path: &Path) -> Result<ZipArchive<File>, String> {
    let file = File::open(path).map_err(|err| err.to_string())?;
    ZipArchive::new(file).map_err(|err| err.to_string())
}

fn names(archive: &ZipArchive<File>) -> Result<Vec<String>, String> {
    archive
        .file_names()
        .map(|name| name.map(|name| name.into_owned()))
        .collect::<Result<_, _>>()
        .map_err(|err| err.to_string())
}

fn relative(name: &str) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for component in Path::new(name).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir => return Err(format!("entry `{name}` goes up with `..`")),
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!("entry `{name}` is absolute"));
            }
        }
    }
    Ok(out)
}

fn plan(names: &[String], prefix: Option<&str>) -> Result<Vec<Entry>, String> {
    let prefix = prefix.map(relative).transpose()?;
    let mut entries = Vec::new();
    for (index, name) in names.iter().enumerate() {
        let path = relative(name)?;
        let path = match &prefix {
            Some(prefix) => match path.strip_prefix(prefix) {
                Ok(rest) => rest.to_path_buf(),
                Err(_) => continue,
            },
            None => path,
        };
        let dir = name.ends_with('/');
        if path.as_os_str().is_empty() && !dir {
            return Err(format!("entry `{name}` has no name under the prefix"));
        }
        entries.push(Entry { index, path, dir });
    }
    Ok(entries)
}

fn make_dirs(dest: &Path, path: &Path) -> std::io::Result<()> {
    let mut current = dest.to_path_buf();
    for part in path.components() {
        current.push(part);
        match current.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => std::fs::remove_file(&current).and_then(|_| std::fs::create_dir(&current))?,
            Err(_) => std::fs::create_dir(&current)?,
        }
        std::fs::set_permissions(&current, Permissions::from_mode(DIR_MODE))?;
    }
    Ok(())
}

fn write_file(archive: &mut ZipArchive<File>, entry: &Entry, target: &Path) -> Result<(), String> {
    if target.symlink_metadata().is_ok() {
        std::fs::remove_file(target).map_err(|err| err.to_string())?;
    }
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(target)
        .map_err(|err| err.to_string())?;
    let mut file = archive
        .by_index(entry.index)
        .map_err(|err| err.to_string())?;
    std::io::copy(&mut file, &mut out).map_err(|err| err.to_string())?;
    std::fs::set_permissions(target, Permissions::from_mode(FILE_MODE))
        .map_err(|err| err.to_string())
}

fn extract(archive_path: &Path, dest: &Path, prefix: Option<&str>) -> Result<(), String> {
    let mut archive = open(archive_path)?;
    let entries = plan(&names(&archive)?, prefix)?;
    std::fs::create_dir_all(dest).map_err(|err| err.to_string())?;
    std::fs::set_permissions(dest, Permissions::from_mode(DIR_MODE))
        .map_err(|err| err.to_string())?;
    for entry in &entries {
        let parent = match entry.dir {
            true => entry.path.as_path(),
            false => entry.path.parent().unwrap_or(Path::new("")),
        };
        let target = dest.join(&entry.path);
        make_dirs(dest, parent).map_err(|err| format!("{}: {err}", target.display()))?;
        if !entry.dir {
            write_file(&mut archive, entry, &target)
                .map_err(|err| format!("{}: {err}", target.display()))?;
        }
    }
    Ok(())
}

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let zip = lua.create_table()?;
    zip.set(
        "list",
        lua.create_function(|lua, raw: String| {
            require_running(lua, "zip.list")?;
            let path = checked_path(lua, &raw)?;
            open(&path)
                .and_then(|archive| names(&archive))
                .map_err(|err| mlua::Error::external(format!("coxia.zip.list: {raw}: {err}")))
        })?,
    )?;
    zip.set(
        "extract",
        lua.create_function(
            |lua, (raw, raw_dest, prefix): (String, String, Option<String>)| {
                require_running(lua, "zip.extract")?;
                let archive = checked_path(lua, &raw)?;
                let dest = checked_path(lua, &raw_dest)?;
                extract(&archive, &dest, prefix.as_deref()).map_err(|err| {
                    mlua::Error::external(format!("coxia.zip.extract: {raw}: {err}"))
                })
            },
        )?,
    )?;
    Ok(zip)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use crate::lua::test_support::running_runtime;

    fn write_archive(path: &Path, entries: &[(&str, Option<&str>)]) {
        let mut writer = ZipWriter::new(std::fs::File::create(path).unwrap());
        let options = SimpleFileOptions::default().unix_permissions(0o600);
        for (name, content) in entries {
            match content {
                Some(content) => {
                    writer.start_file(*name, options).unwrap();
                    writer.write_all(content.as_bytes()).unwrap();
                }
                None => writer.add_directory(*name, options).unwrap(),
            }
        }
        writer.finish().unwrap();
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn list_returns_entry_names() {
        let (lua, dir) = running_runtime();
        let archive = dir.path().join("config/a.zip");
        write_archive(
            &archive,
            &[
                ("theme/", None),
                ("theme/a/login/theme.properties", Some("parent=base")),
                ("META-INF/MANIFEST.MF", Some("x")),
            ],
        );
        lua.globals()
            .set("archive", archive.display().to_string())
            .unwrap();
        let names: Vec<String> = lua.load("return coxia.zip.list(archive)").eval().unwrap();
        assert_eq!(
            names,
            [
                "theme/",
                "theme/a/login/theme.properties",
                "META-INF/MANIFEST.MF"
            ]
        );
    }

    #[test]
    fn extract_strips_the_prefix_and_sets_modes() {
        let (lua, dir) = running_runtime();
        let archive = dir.path().join("config/a.zip");
        let dest = dir.path().join("state/out");
        write_archive(
            &archive,
            &[
                ("theme/a/", None),
                ("theme/a/login/theme.properties", Some("parent=base")),
                ("theme/a/login/messages/messages_en.properties", Some("k=v")),
                ("theme/b/login/theme.properties", Some("other")),
                ("META-INF/MANIFEST.MF", Some("x")),
            ],
        );
        lua.globals()
            .set("archive", archive.display().to_string())
            .unwrap();
        lua.globals()
            .set("dest", dest.display().to_string())
            .unwrap();
        lua.load(r#"coxia.zip.extract(archive, dest, "theme/a/")"#)
            .exec()
            .unwrap();

        let properties = dest.join("login/theme.properties");
        let messages = dest.join("login/messages/messages_en.properties");
        assert_eq!(std::fs::read_to_string(&properties).unwrap(), "parent=base");
        assert_eq!(std::fs::read_to_string(&messages).unwrap(), "k=v");
        assert_eq!((mode(&properties), mode(&messages)), (0o644, 0o644));
        assert_eq!(
            (
                mode(&dest),
                mode(&dest.join("login")),
                mode(&dest.join("login/messages"))
            ),
            (0o755, 0o755, 0o755)
        );
        let mut top: Vec<String> = std::fs::read_dir(&dest)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        top.sort();
        assert_eq!(top, ["login"]);
    }

    #[test]
    fn extract_rejects_zip_slip() {
        let (lua, dir) = running_runtime();
        let archive = dir.path().join("config/a.zip");
        let dest = dir.path().join("state/out");
        let absolute = dir.path().join("state/absolute.txt");
        let cases = [
            ("../evil", None, "`..`"),
            ("theme/a/../../../evil", Some("theme/a"), "`..`"),
            (absolute.to_str().unwrap(), None, "absolute"),
            ("theme/a", Some("theme/a"), "no name"),
        ];
        lua.globals()
            .set("archive", archive.display().to_string())
            .unwrap();
        lua.globals()
            .set("dest", dest.display().to_string())
            .unwrap();
        for (name, prefix, reason) in cases {
            write_archive(
                &archive,
                &[("theme/a/ok.txt", Some("ok")), (name, Some("evil"))],
            );
            lua.globals().set("prefix", prefix).unwrap();
            let err = lua
                .load("coxia.zip.extract(archive, dest, prefix)")
                .exec()
                .unwrap_err()
                .to_string();
            assert!(err.contains(name) && err.contains(reason), "{name}: {err}");
            assert!(!dest.exists(), "{name}: wrote into dest");
            assert!(!dir.path().join("state/evil").exists(), "{name}");
            assert!(!dir.path().join("evil").exists(), "{name}");
            assert!(!absolute.exists(), "{name}");
        }
    }
}
