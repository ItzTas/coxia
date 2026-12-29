# Coxia

Coxia brings up a development environment that spans several repositories: host processes (API, front end, workers) and containers (databases, an identity provider). You describe each environment in Lua, run `coxia up`, and Coxia starts everything in dependency order, waits until each piece is ready, and wires the processes together with the connection details of the services they need. `coxia down` stops it again.

The configuration is a Lua file. Runners (how a process starts), service kinds (how a container is built and configured), commands, list formats and hooks come from plugins, which are also Lua. Coxia ships five: `background`, `tmux`, `postgres`, `keycloak` and `mailpit`.

Coxia runs on Linux. Containers need `docker compose`. The `tmux` plugin needs tmux 3.2 or later.

## Install

On Arch Linux, install Coxia from the AUR:

```sh
paru -S coxia
```

`coxia` builds from source and `coxia-bin` installs the prebuilt binary. Each [GitHub release](https://github.com/ItzTas/coxia/releases) also has binaries for x86_64 and aarch64.

With a Rust toolchain and a C compiler, `cargo install` builds the latest release from [crates.io](https://crates.io/crates/coxia):

```sh
cargo install coxia
```

From a clone of the repository, `cargo install --path .` builds and installs the current code. The Arch packages include shell completions. Without a package, `coxia completions` prints them (see [Commands](#commands)).

## A first environment

Put this in `~/.config/coxia/init.lua`:

```lua
env "shop" {
  applies = { "~/code/shop-*" },
  processes = {
    api = {
      path = "~/code/shop-api",
      run = "./gradlew bootRun",
      ready = { http = "http://localhost:8080/health" },
    },
    web = {
      path = "~/code/shop-web",
      run = "npm run dev",
      after = { "api" },
      ready = { tcp = 5173 },
    },
  },
}
```

Then, from inside `~/code/shop-web`:

```sh
coxia up
coxia status
coxia logs -f
coxia down
```

`coxia up` picks the environment whose `applies` pattern matches the current directory. Name one explicitly with `coxia up shop`.

## Where things live

| What | Where |
| --- | --- |
| Central config | `$XDG_CONFIG_HOME/coxia/init.lua` (default `~/.config/coxia/init.lua`) |
| User plugins | `$XDG_CONFIG_HOME/coxia/plugins/<name>/init.lua` |
| Per-repository config | `.coxia.lua`, found by walking up from the current directory |
| State | `$XDG_STATE_HOME/coxia` (default `~/.local/state/coxia`) |

The state directory holds `envs/<env>.json` (what is running), `shared.json`, `instances.json` (the instances rules made, see the `rule` section), `trust.json`, `plugins/<name>.json` (each plugin's private store), `compose/<project>.json` (generated compose files), `logs/<env>/<process>.log`, `plugins/keycloak-themes/<project>/<service>/<theme>/` (the unpacked themes the keycloak plugin copies into its container), `snapshots/<env>/<name>/` (a `manifest.json` and one folder per service, written by `coxia snapshot save` into `.<name>.partial` first and renamed when complete), `tmux/` (short-lived start files of the tmux runner) and `locks/`. Coxia creates the directory and its folders with mode 0700, because logs can hold credentials. `HOME` must be set.

Compose project names are `<prefix>-shared` for shared services and `<prefix>-<env>` for the rest, where dots and colons in the env name become dashes. The prefix is `coxia` unless the environment variable `COXIA_COMPOSE_PREFIX` says otherwise. It mainly lets tests run side by side without touching real containers.

## Loading order

1. Plugins load: the built-in ones first, then every folder under `plugins/` in name order.
2. `init.lua` from the config directory is evaluated. It is your own file and is always trusted.
3. The directories named by its `include` calls are read (see below).
4. If the current directory is inside a repository with a `.coxia.lua`, that file is evaluated, then its own includes.
5. Coxia checks everything declared and builds one configuration. Any error here exits with code 2.

A configuration file only declares things. While it loads, `coxia.exec`, `coxia.http` and the other functions that touch the system raise an error. They work later, inside plugin functions, hooks, `vars` functions and commands. The Lua runtime has no `io`, `dofile` or `loadfile`, and `os` is reduced to `getenv`, `time`, `date` and `clock`. `print` writes to stderr, so it never mixes with `--json` output. Inside a command's `run`, it writes to stdout. `require` finds modules in the config directory.

## Configuration reference

A file can contain the calls below. Names must be unique across all loaded files, and no two of an env, a rule and a service can share one.

### env

```lua
env "name" { ... }
```

The name matches `[a-z0-9][a-z0-9._:-]*`. After mapping `.` and `:` to `-`, it must not be `shared`, and two envs may not map to the same string. Unknown keys are an error, and the message lists the accepted ones.

| Key | Meaning |
| --- | --- |
| `applies` | List of glob patterns. The env applies when the current directory, or any parent, matches. `~` is expanded and `*` does not cross `/`. |
| `groups` | List of group names, used by `coxia list <group>`. |
| `requires` | List of service names and env names. Required envs come up first and stay up while this env runs. |
| `runner` | Default runner for the env's processes. |
| `vars` | Table of strings, or a function that returns one. Applies to every process. |
| `processes` | Table of process name to process definition. |
| `logs` | Log selection, see below. |
| `<service name>` | Contribution to a required service, for example `postgres = { database = "shop" }`. The service must be in `requires`. |
| `<plugin name>` | Settings for a plugin that declares `env_settings`, for example `tmux = { windows = ... }`. |

Process keys:

| Key | Meaning |
| --- | --- |
| `path` | Working directory. Required. Relative paths resolve against the directory of the file that declares the env, or, for a rule's instance, against the matched directory. `~` is expanded. |
| `run` | Shell command. Required. |
| `runner` | Runner for this process. Order of precedence: process, env, `settings`, then `background`. |
| `vars` | Environment variables, as a table or a function. These override the env's `vars`. |
| `env_file` | A file name or a list of them, relative to `path`. Coxia writes the process's variables into it. |
| `ready` | One of `{ tcp = port }`, `{ http = url }` or `{ log = text }`, plus an optional `timeout` in seconds (default 180). |
| `after` | Names of processes in the same env that must be ready first. |
| `url` | A URL shown in `up`, `status` and `down` output. |
| `stop_grace` | Seconds between TERM and KILL when stopping (default 10). |

Readiness checks: `tcp` tries `127.0.0.1:<port>` and `[::1]:<port>` at the same time and passes when either accepts. `http` sends a GET and accepts any status below 500. `log` looks for the text in the process's log. Startup fails if the process exits first or the timeout passes, and the error shows the last log lines.

A `vars` function receives one table. It holds the exports of each required service by service name (`s.postgres.url`) and, under `s.env`, the same for each required env (`s.env["shop-api"].keycloak.realm`). Values may be strings, numbers or booleans. Which keys a service exports depends on its plugin; see the plugin sections below.

`env_file` rules: a new file is created with mode 0600 and added to the repository's `.git/info/exclude`. A file that starts with the line `# Generated by coxia. Edits are overwritten by `coxia up`.` is rewritten whole. Any other existing file gets a block between a `# >>> coxia` line and a `# <<< coxia` line, and the rest of the file is left alone. A file tracked by git is refused (exit 2), and so is a damaged block. A value that contains `'` along with `$`, a backtick, `"`, `\` or a newline uses sh's `'\''` escape, so only sh reads it correctly.

`logs` keys: `default` is the list of names `coxia logs` shows when you name none. `views` maps a view name to a list of process names, so `coxia logs backend` can expand to several. `hide` maps a process name to a list of substrings, and lines containing one are dropped.

A contribution `{ use = "other-env" }` makes this env use the service as configured by another env's contribution instead of declaring its own. The other env must be running already.

### rule

```lua
rule "kc-theme" {
  applies = { "~/code/*-keycloak" },
  env = function(m)
    return {
      requires = { "keycloak" },
      processes = { theme = { path = ".", run = "npm run watch" } },
    }
  end,
}
```

A rule makes an env, called an instance, for the directory you run Coxia in. When the current directory or one of its parents matches `applies`, Coxia takes the nearest matching directory and calls `env(m)` with `m = { dir = "<that directory, absolute and canonical>", name = "<its last path component>" }`. The table it returns is checked like the body of `env "..." { ... }`, except that it cannot set `applies`. Relative paths in it, such as a process `path`, resolve against `m.dir`.

The instance is named `<rule>:<slug>`. The slug is `m.name` in lowercase, with every character outside `[a-z0-9._-]` replaced by `-`, and an `x` in front when it does not start with a letter or digit. From `~/code/shop-keycloak/src`, the rule above makes `kc-theme:shop-keycloak`. An instance works like any env with `up`, `down`, `status`, `logs`, `reset` and snapshots, and it applies anywhere inside its directory. When the current directory matches both envs and rules, all of them are candidates for the prompt described under Commands.

Coxia remembers every instance it brings up in `instances.json` in the state directory: its name, the rule and the canonical directory. The entry stays after `down`, so `coxia list`, `status`, `down`, `up <instance>` and the snapshot commands find the instance from any directory. Coxia does not scan the disk for directories a rule could match, so an instance you never ran `up` for is unknown: `coxia up <rule>:<slug>` for it fails and says to run `coxia up` from inside that directory once. An entry that has no state (the instance is down) is dropped the next time Coxia loads and finds its directory gone, its rule no longer declared, or the rule no longer matching the directory. An instance that is running keeps its entry, and `down` still works for it from the recorded state even when its rule was removed. An instance whose rule is no longer declared is forgotten after its `down`, as long as every config file loaded (an untrusted file that was skipped could still declare the rule, so then the entry stays). A damaged `instances.json` is ignored with a warning, and `coxia up` for an instance refuses to overwrite it until you fix or delete it.

Rule names match `[a-z0-9][a-z0-9._-]*` (no `:`). `env(m)` runs while the configuration loads. It returns the env table and nothing more: it cannot call the `coxia` functions that touch the system (such as `coxia.exec`), and it cannot call `env`, `rule`, `service`, `include` or any other declaration. An error in it is a configuration error (exit 2) that names the rule, its file and the matched directory. An env whose name starts with `<rule>:` is a configuration error, because that prefix belongs to the rule's instances. So is an instance that maps to the same compose project and tmux session as an env. `requires` cannot name a rule or an instance.

### service

```lua
service "name" { kind = "postgres", shared = true, keep = true, ...options }
```

`kind` is required and must be provided by a plugin. `shared` runs one container for every env that requires the service, in the `<prefix>-shared` compose project. Without it, each env that requires the service gets its own container. `keep` (only meaningful with `shared`) leaves the container running after the last env using it goes down. The remaining keys are the kind's options. Service names match `[a-zA-Z0-9][a-zA-Z0-9._-]*`.

### settings

```lua
settings { runner = "tmux" }
```

At most one call across all files. `runner` is the default runner for processes that name none (default `background`).

### include

```lua
include { "~/code/shop-api", "~/code/shop-web" }
```

Each entry is a directory. Coxia reads `<directory>/.coxia.lua`. Relative entries resolve against the directory of the file that lists them. A missing file is an error.

### format

```lua
format "name" {
  render = function(envs) return "text" end,
}
```

Selected with `coxia list --format name`. `envs` is a list of `{ name, groups, running, here, rule, live }`. `rule` is the name of the rule an instance comes from, `nil` for other envs. `live` is true when a host process of the env is alive, or when the env has state and runs only containers.

### command

```lua
command "name" {
  help = "One line shown in coxia --help",
  run = function(args, ctx) end,
}
```

Coxia runs it as `coxia name args...`. The name can have several words (`"db reset"`); the longest match wins. `args` is the list of remaining words. A command name cannot start with a built-in subcommand name, and two commands cannot share a name. Plugin commands appear under "Plugin commands" in `coxia --help`.

### hook

```lua
hook "after_up" (function(env, ctx) end)
```

Events are `before_up`, `after_up` and `after_down`. `env` is `{ name, processes = { <name> = { path, runner } }, settings = { <plugin> = table } }`.

Hooks run for every env that `up` brings up, required envs included, and for every env that `down` stops. `after_down` gets the `env` table that `up` recorded. When the config does not load, only plugin hooks run. Plugin hooks run first, in plugin load order, then config hooks in file order. A `before_up` failure aborts before any node starts (exit 1). A failure in `after_up` or `after_down` is printed to stderr, the remaining hooks still run, the report is still printed, and the exit code is 1.

## Trust

`.coxia.lua` files can run code on your machine, so Coxia runs one only after you approve its exact content. Coxia stores approval as a SHA-256 hash in `trust.json`, so editing the file revokes it.

```sh
coxia allow            # the .coxia.lua above the current directory
coxia allow path/to/.coxia.lua
coxia deny
```

Read-only commands (`list`, `status`, `logs`, `exclude`, plugin commands) and `down` skip an untrusted file and print a warning with the command to run. `up` refuses and exits with code 2.

## Commands

Every command accepts `-h`/`--help`. `coxia --version` prints the version. `coxia` with no arguments prints the help and exits with code 2.

Commands that take an `ENV` pick the env this way when you omit it: the envs whose `applies` match the current directory, plus the instances that rules make here. One match is used. Several matches open a numbered prompt when stdin is a terminal, and otherwise fail with the candidates listed. No match fails.

| Command | What it does |
| --- | --- |
| `coxia up [ENV] [--json]` | Starts the env and everything it requires, in dependency order, and waits for readiness. It prints one line per process or service, then plugin summary lines and a `logs:` hint. Ctrl-C stops the start-up and leaves what already started running. If `up` is still waiting for another coxia to release a lock, Ctrl-C ends it right away and nothing starts. |
| `coxia down [ENV] [--force] [--json]` | Stops the env's processes in reverse start order and its containers (containers are stopped, not removed, so data volumes survive). Envs that required this env are stopped first only with `--force`; without it Coxia refuses. Envs that were started only to serve this one stop with it. Shared containers stay while another env still uses them or `keep` is set, and `down` says so. `down` works from what `up` recorded in the state, so it still stops an env whose config changed, is no longer trusted or does not load. Without `ENV`, when the config does not load or no env applies here, it exits 2 and lists the envs that have state. |
| `coxia reset [ENV] [--service NAME]... [--force] [--yes] [--json]` | Deletes the data the env owns in its services and brings it up again, clean: the processes stop, the containers keep running (or start), each kind's `reset` deletes the data, then `up` runs as usual, so `apply` creates it again and seeds run again. Only contributions the env owns are reset, never a `{ use = ... }` contribution and never the data of the envs it requires. `--service` (repeatable) limits the reset to those services; naming one the env does not own, or whose kind has no `reset`, exits 2. Without it, owned contributions whose kind has no `reset` are listed as skipped. In a terminal it lists what it will delete and asks `[y/N]`; without a terminal `--yes` is required, otherwise it exits 2. It refuses while a running env requires this one or uses its data on a service being reset, and names it; `--force` stops those envs first and does not bring them back up. An env that was down is left up. The output is the `up` output plus `reset: <service> (<name>)` lines. |
| `coxia snapshot save [NAME] [--env ENV] [--force] [--json]` | Saves the data the env owns into a snapshot. Each owned contribution whose kind has `snapshot` writes its data into a folder Coxia creates for that service. The env's services must be up and ready, otherwise it exits 1 and tells you to run `coxia up`. Processes keep running. `NAME` matches `[a-z0-9][a-z0-9._-]*` and defaults to the local time, `YYYYMMDD-HHMMSS`. A name that already exists exits 2 unless you pass `--force`, which replaces it once the new snapshot is complete. `{ use = ... }` contributions and kinds without `snapshot` are listed as skipped. If a kind fails, the new snapshot is deleted and an existing one with that name stays as it was. |
| `coxia snapshot restore NAME [--env ENV] [--force] [--yes] [--json]` | Puts a snapshot's data back and brings the env up again. It follows `reset`: the same confirmation (`--yes` without a terminal), the same refusal while another running env depends on the data (`--force` stops it), the processes stop, the services become ready, each kind's `restore` replaces the data, then `up` goes on as usual. If the env no longer owns a service in the snapshot, or that service's kind or owned name changed, it exits 1 before touching anything. The output is the `up` output plus `restored: <service> (<name>)` lines. |
| `coxia snapshot list [--env ENV] [--json]` | Lists the env's snapshots, oldest first: name, local creation time, services and size. Sizes below 1 KiB print as bytes (`512 B`), larger ones in KiB, MiB, GiB or TiB, with one decimal below 10 (`3.4 MiB`) and none from 10 up (`12 KiB`). |
| `coxia snapshot rm NAME [--env ENV] [--json]` | Deletes a snapshot without asking. A name that does not exist exits 2. |
| `coxia status [ENV] [--json]` | Shows each process and service of every env with state, or of one env. It prints nothing when nothing has been started. |
| `coxia logs [NAMES...] [--env ENV] [-f] [--except NAMES] [--since DURATION] [--grep TEXT] [--timestamps] [--json]` | Merges the logs of processes and containers. `NAMES` are process names, service names or views; with none, the env's `logs.default` or everything. `--except` takes one name per flag or a comma list. `--since` takes `<n>s`, `<n>m`, `<n>h` or `<n>d`; lines without a timestamp always pass. `--grep` is a plain substring. `--timestamps` adds local `HH:MM:SS.mmm`. `-f` follows. The command works after `down` or a crash. |
| `coxia list [GROUP] [--here] [--format NAME] [--json]` | Lists env names. An instance is followed by `  (rule <name>)`. `--here` keeps envs that apply to the current directory. `--format` renders through a format and cannot be combined with `--json`. |
| `coxia plugins [--json]` | Lists loaded plugins and what each provides. |
| `coxia exclude [--json]` | Adds `.coxia.lua` and the env files of this repository's processes to its `.git/info/exclude`, and prints what it added. Exits 2 outside a git repository. |
| `coxia allow [PATH] [--json]` | Trusts a `.coxia.lua` (default: the nearest one above the current directory). Exits 2 when the file does not exist. |
| `coxia deny [PATH] [--json]` | Withdraws that trust. |
| `coxia completions SHELL` | Prints the completion script for `bash`, `elvish`, `fish`, `powershell` or `zsh`. It covers the built-in commands, not the ones plugins and service kinds add. |

Service commands: a service whose kind declares `commands` is run as `coxia <service> <command> [ARGS...] [--env ENV]`. `--env` can go anywhere after the service name and may be given once; without it the env comes from the current directory, as above. The env must list the service in `requires`, and a `{ use = "other" }` contribution is followed, so the command acts on the service of the env it points to. A service with commands cannot be named like a built-in subcommand or the first word of a plugin command. They appear under "Service commands" in `coxia --help`.

Every `--json` output is a single JSON document with `"version": 1`, except `logs --json`, which prints one document per line. Shapes are in [docs/json-output.md](docs/json-output.md).

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Success. |
| 1 | The command ran and failed: a process or container did not become ready, a plugin function raised an error, a hook failed, an I/O error. Also a `reset` or `snapshot restore` you answer `n` to at the prompt: it prints `cancelled, nothing was reset` (or `restored`) and exits 1, so a script can tell nothing happened. |
| 2 | Bad usage or bad configuration: unknown env or flag, an invalid or untrusted config file, a plugin that fails to load, a tracked env file. |

Coxia writes errors to stderr, prefixed with `coxia:`.

## Built-in plugins

### background

The default runner. It starts the command with `sh` in its own process group, with the process variables in its environment, and stops it by signalling the group (TERM, then KILL after `stop_grace`). Output goes to the process log with a millisecond timestamp on every line.

### tmux

This plugin needs tmux 3.2 or later. Each env gets a tmux session named `coxia-<env>`, with dots and colons in the env name replaced by dashes. Contributions:

- Runner `tmux`: the process runs in its own window.
- Env setting `tmux = { windows = { ... } }`, a list of windows in layout order. Each window has a `name` and exactly one of:
  - `proc = "<process>"`: shows that process. The process runs with the `tmux` runner unless you set another runner on it, which is a config error.
  - `cmd = "<command>"`: runs a command. It may also have `dir`, which is then the command's working directory.
  - `dir = "<path or process name>"`: opens a shell there. A value that names a process uses that process's path; anything else is a path.
  - `logs = { "<name>", ... }`: runs `coxia logs <names> --env <env> -f`.

  Processes with the `tmux` runner that no window lists get windows after the listed ones. Process variables named `COXIA_GO`, `COXIA_RUN`, `COXIA_WAIT` or `COXIA_SETUP` are refused.
- Command `coxia tmux attach [env]`: attaches to the session, or switches the client when you are already inside tmux.
- Format `tmux-status`: `coxia list --format tmux-status` prints a short line for a status bar with the envs whose `live` field is true. It reads only Coxia state and never calls Docker.
- Hooks: `before_up` creates the non-process windows. `after_down` closes the session.

```lua
env "shop-web" {
  applies = { "~/code/shop-web" },
  tmux = {
    windows = {
      { name = "web", proc = "web" },
      { name = "api-logs", logs = { "api" } },
    },
  },
  processes = { web = { path = ".", run = "npm run dev", ready = { tcp = 5173 } } },
}
```

### postgres

This service kind runs PostgreSQL. Images older than 18 are not supported (the data volume path differs).

Service options: `port` (default 5432, published on 127.0.0.1 only), `image` (default `postgres:19`), `password` (superuser password; generated and stored when omitted), `ready_timeout` in seconds.

Contribution keys (exactly one of `database` or `use`):

| Key | Meaning |
| --- | --- |
| `database` | Database to create. Also the role name unless `user` is set. |
| `user` | Role that owns the database. `postgres` and other reserved names are rejected. |
| `password` | Role password. Generated and remembered when omitted. Envs that share a role must declare the same password, or none. |
| `seed` | `{ files = { "seeds/a.sql" }, after = "<process>" }`. The files run once, in one transaction each, after the named process is ready, and again only when their content changes. Relative paths resolve against the directory of the file that declares the env. |
| `use` | Use another env's database. |

Exports: `host`, `port`, `database`, `user`, `password`, `url` (`postgres://...`, percent-encoded), `jdbc_url`.

Reset: `coxia reset` drops the env's database (`drop database ... with (force)`, which ends open connections), keeps the role, and forgets the seed hashes, so the next `up` creates the database again and runs the seeds again.

Snapshots: `coxia snapshot save` runs `pg_dump --format=custom` on the env's database and keeps the dump in the snapshot, together with the seed hashes. `coxia snapshot restore` creates the role if it is missing, drops and recreates the database (open connections are ended), loads the dump with `pg_restore --no-owner --role=<user>` so the env's role owns every object, and writes the saved seed hashes back. The next `up` then runs only the seeds whose files changed since the save. A failing `pg_dump` or `pg_restore` fails the command with its error output, passwords removed.

Command: `coxia <service> psql [psql args...] [--env ENV]` opens `psql` inside the container as the env's role, connected to its database, with your terminal attached. Extra arguments go to `psql`, so `coxia postgres psql -c 'select 1'` works. A non-zero exit from `psql` makes the command fail with exit code 1.

### keycloak

This service kind runs Keycloak in `start-dev` mode and keeps one realm matching your declaration. Running `up` again applies the declaration to an existing realm without removing what you did not declare.

Reset: `coxia reset` deletes the env's realm and `apply` creates it again from the declaration. Users, clients and groups you added by hand are gone and every user id changes; the summary says so once (`note: user ids changed (realm recreated)`).

Snapshots: this kind has no `snapshot`, so `coxia snapshot save` skips it and `coxia snapshot restore` leaves the realm as it is now. If you restore a snapshot taken before a `coxia reset` recreated the realm, rows in your database that point at Keycloak user ids still hold the old ids, and those users no longer exist.

Service options: `port` (default 8080) and `management_port` (default 9000), both published on 127.0.0.1 only, `image` (default `quay.io/keycloak/keycloak:26.8.2`), `ready_timeout` (default 300 seconds). The admin password is generated once and kept in the plugin's state file, `plugins/keycloak.json`. If a data volume was created with a different password, `up` fails with the steps to reset it.

Contribution keys (exactly one of `realm` or `use`):

| Key | Meaning |
| --- | --- |
| `realm` | Realm name. |
| `roles` | Realm role names. |
| `client_scopes` | List of `{ name, protocol?, include_in_token_scope?, mappers? }`. Each mapper is `{ name, type, config? }`. |
| `clients` | List of `{ id, public?, direct_access?, redirect_uris?, web_origins?, default_scopes?, optional_scopes?, token_params?, secret?, roles?, service_account? }`. New clients are public with standard flow on. `token_params` only affects the `token` command, see below. |
| `groups` | List of `{ name, roles?, children? }`, nested up to 8 levels. Names cannot contain `/`. |
| `organizations` | List of `{ name, alias?, domains? }`. Declaring any turns organizations on for the realm. The alias defaults to a slug of the name. Keycloak 26.8 refuses to change the alias of an existing organization. |
| `users` | List of `{ name, password, email?, first_name?, last_name?, roles?, client_roles?, groups?, organizations? }`. Names need at least 3 characters and are lowercased. A missing email or name gets a development default. `groups` entries are full paths such as `/tenant/admins`. |
| `themes` | List of `{ jar, build?, cwd? }`: theme jars to install, see Themes below. |
| `login_theme` | Login theme of the realm. Defaults to the only installed theme that has a `login` type. |
| `account_theme` | Account console theme of the realm. |
| `email_theme` | Email theme of the realm. |
| `smtp` | Mail server of the realm, for example `{ host = "mail", port = 1025 }`. See Email below. |
| `customize` | `function(kc)` called last. `kc.get(path)`, `kc.post(path, body)`, `kc.put(path, body)` and `kc.delete(path)` call the admin API and return `{ status, json, body }`. Paths are relative to `/admin/realms/<realm>` and are not confined to it. |

Exports: `url`, `realm`, `issuer_uri`, `admin_url`, `secrets`. The `up` summary lists the declared users with their passwords. When `themes` is set, it also prints `login: <url>/realms/<realm>/account`, a page that shows the realm's login.

A confidential client (`public = false`) has a secret. Coxia uses the declared `secret`, or generates one the first time, and keeps it in `plugins/keycloak.json`. Every `up` sets that secret on the client, so it stays the same after `coxia reset` or after someone regenerates it in the admin console. Coxia keeps using the last secret when `secret` is removed from the declaration. Declaring `secret` on a public client is an error. A process reads the secrets from the `secrets` export, a table from client id to secret, for example `CLIENT_SECRET = s.keycloak.secrets["my-api"]`. Coxia never prints a client secret.

A client with `service_account` can log in as itself through the client credentials grant. `service_account = { roles = { ... }, client_roles = { [client id] = { ... } } }` gives its service account user realm roles and client roles. Both keys are optional. Such a client is confidential, so `public = true` next to `service_account` is an error. `client_roles` can name the roles of built-in clients such as `realm-management`, or of declared clients, whose roles come from their `roles` list. Users accept `client_roles` in the same shape. Keycloak's Admin REST API answers 401 to tokens from a client without the built-in `kc-admin-api` client scope, so a client whose tokens call that API declares `default_scopes = { "kc-admin-api" }`.

Email: without `smtp`, a new realm cannot send mail, so sign-up and password reset fail when they need it. `smtp` is the realm's `smtpServer` table with Keycloak's own field names: `host` (required), `port`, `from`, `fromDisplayName`, `replyTo`, `ssl`, `starttls`, `auth`, `user`, `password` and the rest. Keycloak uses port 25 when `port` is missing, and Coxia sets `from` to `keycloak@example.com` when you leave it out. The table replaces the realm's mail settings on every `up`; removing `smtp` from the declaration leaves them as they are. Keycloak connects from inside its container, so `localhost` there is the container itself. To catch the mail locally, use a [`mailpit`](#mailpit) service.

Themes: on every `up`, `apply` first runs each entry's `build` with `sh -c` in `cwd`. `cwd` defaults to the env's base directory, which for a rule instance is the matched directory. If `build` exits non-zero, `up` fails and shows the last 20 lines of its output, stdout and stderr together in the order they were printed. Then the plugin reads the jar and copies each `theme/<name>/` folder in it into the Keycloak container as `/opt/keycloak/themes/<name>`, replacing the old copy. A relative `jar` or `cwd` resolves against the base directory. A `jar` outside the folders Coxia may touch (the config directory, the state directory, every process `path` and every env's base directory) is refused. A theme name found in two jars of the same env is an error naming both jars. Keycloak in `start-dev` does not cache themes, so a changed theme shows up without a restart.

If `login_theme` is not set and the jars hold exactly one theme with a `login` type, that theme becomes the realm's login theme. If they hold several, `up` fails and lists them. `login_theme`, `account_theme` and `email_theme` are applied on every `up`. A theme name Keycloak does not have fails `up` before the realm changes.

A theme stays installed after `down`. A theme copied into the Keycloak container is lost when the container is recreated; running `coxia up` in the theme's repository installs it again. The plugin records which env last installed each theme name on each Keycloak service. If a running env installed the same name from a different jar, `up` fails, names that env, and asks you to give one of the themes another `themeName`. If that env is down, `up` replaces its theme.

One rule covers a set of Keycloakify theme repositories:

```lua
local root = "~/code/themes"

rule "kc-theme" {
  applies = { root .. "/*-keycloak", root .. "/*-keycloak-theme" },
  env = function(m)
    return {
      requires = { "keycloak" },
      keycloak = {
        realm  = m.name,
        themes = { {
          build = "yarn build-keycloak-theme",
          jar   = "dist_keycloak/keycloak-theme-for-kc-all-other-versions.jar",
        } },
        users  = { { name = "teste", password = "teste" } },
      },
    }
  end,
}
```

From inside `shop-keycloak`, `coxia up` builds the jar, starts the shared Keycloak if it is not running, creates the realm `shop-keycloak` with the theme as its login theme and a test user, and prints the account URL. Edit the theme and run `coxia up` again to see the change. `coxia down` leaves the shared Keycloak running for the envs that still use it.

Each theme repository gets its own realm, so a product's login never depends on which theme repository ran `up` last. A product env that wants the theme in its own realm names it once a theme instance has installed it:

```lua
keycloak = { realm = "shop", login_theme = "keycloak-theme" },
```

Command: `coxia <service> token [<user>] [--client ID] [--param KEY=VALUE]... [--json] [--env ENV]` prints an access token, so `curl -H "Authorization: Bearer $(coxia keycloak token admin)" ...` works. With a user it uses the password grant with the password from `users`. Without one it uses the client credentials grant, which logs the client in as its service account. The request also sends the client's `token_params`, a table of extra form fields. Keycloak adds an optional client scope to a token only when the request names it, so a client whose application asks for organizations declares `token_params = { scope = "openid organization:*" }`. `--param KEY=VALUE` adds a field or replaces the one from `token_params`, and `--param KEY=` leaves it out. Neither can set `client_id`, `client_secret`, `grant_type`, `password` or `username`: Coxia sends those itself. The client is `--client ID`. Without the flag, a token for a user uses the only client with `direct_access = true`, and a token without a user uses the only client with `service_account`. With none or several such clients the command fails and says which key to set on one client or to pass `--client`. A confidential client sends the secret Coxia keeps for it. `--json` prints `{ "version": 1, "token": { ... } }` with the whole token response. Keycloak errors are shown with their `error_description`.

### mailpit

This service kind runs [Mailpit](https://mailpit.axllent.org), a mail server for development. It accepts every message, delivers none, and shows them on a web page.

Service options: `port` of the web page (default 8025) and `smtp_port` (default 1025), both published on 127.0.0.1 only, and `image` (default `axllent/mailpit:v1.35.1`). Envs have nothing to declare under the service's name. Messages are lost when the container is recreated.

Exports: `url`, `smtp_host` and `smtp_port`, for a process that sends mail itself. The `up` summary prints `mail: <url>`.

To give a Keycloak realm a mailbox, point `smtp` at the service's name and at port 1025, the port inside the container (`smtp_port` only changes the one on your machine):

```lua
service "keycloak" { kind = "keycloak", shared = true }
service "mail" { kind = "mailpit", shared = true }

env "shop" {
  requires = { "keycloak", "mail" },
  keycloak = {
    realm = "shop",
    smtp = { host = "mail", port = 1025 },
  },
}
```

Both services must be `shared`, or neither. Otherwise they run in different compose projects and Keycloak cannot find the name.

## Plugins and the Lua API

User plugins, the declaration format and the `coxia` Lua API are described in [docs/plugins.md](docs/plugins.md).

## License

[MIT](LICENSE)
