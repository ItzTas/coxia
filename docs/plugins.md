# Plugins

A plugin adds runners, service kinds, commands, list formats, hooks, per-env settings, or any mix of them. The built-in plugins (`background`, `tmux`, `postgres`, `keycloak`, `mailpit`) use the same mechanism as the ones you write, and make good examples to read.

## Plugins are not sandboxed

A plugin is Lua code that runs with your user's rights. It can start any program, read and write the files `coxia.fs` allows, and call any URL. Install only plugins you have read. The few limits that exist (no `io`, no `dofile`, no native modules, and an `os` reduced to `getenv`, `time`, `date` and `clock`) steer plugin code toward the `coxia` API. They are not a security boundary. `print` writes to stderr, so it never mixes with `--json` output. Inside a command's `run`, it writes to stdout. Module tables embedded in Coxia are shared between plugins and writable, so one plugin can change what another sees.

## Loading rule

1. The built-in plugins load first.
2. Every folder `$XDG_CONFIG_HOME/coxia/plugins/<name>/` that contains an `init.lua` loads next, in name order.
3. A plugin that declares `replaces = "<name>"` removes the built-in plugin of that name. Replacing anything that is not built in is an error.
4. Two plugins that contribute the same runner, kind, command or format name, or share a plugin name, are an error naming both.

The folder name must equal the plugin's `name`. User plugins can `require` modules from the config directory (`<config>/?.lua` and `<config>/?/init.lua`). Built-in plugins can only require modules embedded in Coxia.

Plugin load problems (a bad declaration, a name clash, a wrong `api`) exit with code 2. A plugin function that raises an error while Coxia runs it exits with code 1, with a message naming the plugin and the function.

## Declaration

`init.lua` returns the result of `coxia.plugin { ... }`. Unknown keys are an error, and the message lists the accepted ones.

```lua
return coxia.plugin {
  name = "greeter",
  api = 1,
  commands = {
    greet = {
      help = "Print a greeting",
      run = function(args, ctx)
        coxia.log.info("hello " .. (args[1] or "world"))
      end,
    },
  },
}
```

| Key | Meaning |
| --- | --- |
| `name` | Required string, equal to the folder name. |
| `api` | Required integer. Must equal `coxia.API_VERSION` (currently 1). |
| `replaces` | Name of a built-in plugin to replace. |
| `runners` | Table of runner name to runner. |
| `kinds` | Table of kind name to kind. |
| `commands` | Table of command name to `{ help, run }`. Names can have several words. They cannot start with the name of a built-in subcommand. |
| `formats` | Table of format name to `{ render }`. |
| `hooks` | Table with any of `before_up`, `after_up`, `after_down`. |
| `env_settings` | A schema (see below) for a key that envs can set under the plugin's name. |
| `check` | `function(settings, env)`, see below. |

A command's `run(args, ctx)` receives the words after the command name and a context table. A format's `render(envs)` receives a list of `{ name, groups, running, here, rule, live }` and returns a string. A hook receives `(env, ctx)` where `env` is `{ name, processes = { <name> = { path, runner } }, settings = { <plugin> = table } }`. Hooks run for every env that `up` brings up and every env that `down` stops. For `after_down`, `env` is the table `up` recorded, so the hook still runs when the config changed or does not load. See the README for ordering and failure rules.

### The context table

Coxia passes a `ctx` table to the functions it calls on a plugin:

| Field | Meaning |
| --- | --- |
| `exe` | Path to the running `coxia` binary. |
| `home` | The user's home directory. |
| `state_dir` | Coxia's state directory. |
| `store` | A private key-value store for this plugin, kept in `plugins/<name>.json` in the state directory. `store:get(key)` returns the value or `nil`. `store:set(key, value)` saves any JSON-compatible value. |
| `env` | The env name, when one applies. |
| `base_dir` | The directory of the file that declares the env, or the matched directory for a rule's instance. Relative seed or template paths resolve against it. |
| `settings` | The env's settings table for this plugin, when the env sets one. |
| `snapshot_dir` | Only in a kind's `snapshot` and `restore`: the absolute path of the folder that holds this service's part of the snapshot. `coxia.fs` and the `stdout_file`/`stdin_file` options of `coxia.compose.exec` accept paths inside it. During `snapshot` it is a temporary folder that Coxia renames once every service is saved, so do not put absolute paths to it in the table `snapshot` returns. |

`env`, `base_dir` and `settings` are absent when the call is not about a known env. `stop` and `alive` on a runner never get them.

### Schemas for settings, options and contributions

A schema is a Lua value that Coxia checks configuration against:

- A string names a scalar type: `"string"`, `"number"`, `"integer"`, `"boolean"`, `"function"`, `"table"`. A trailing `?` makes it optional (`"integer?"`).
- A table is a record. Each key is a field name and each value is a schema. Keys not listed are rejected, and required fields that are missing are rejected.
- `coxia.schema.list(x)` is a list whose items match `x`.
- `coxia.schema.opt(x)` makes `x` optional.

```lua
env_settings = {
  windows = coxia.schema.opt(coxia.schema.list({ name = "string", dir = "string?" })),
}
```

An env sets this as `greeter = { windows = { ... } }`. A service named like the plugin is rejected, because the names share one space with env keys.

### check

`check(settings, env)` runs while the configuration loads, once per env that sets this plugin's key, after the schema check. `env` is `{ name, processes = { <name> = { path, runner } } }` where `runner` is the explicit runner or `nil`. It must not have side effects, and the `coxia` functions that touch the system are not available. An error becomes a configuration error (exit 2) naming the env and the plugin. It may return `{ runners = { <process> = "<runner>" } }` to set the runner of processes that have none of their own. That is how the `tmux` plugin gives `proc` windows their runner.

## Runners

A runner starts and stops host processes. It is a table with three functions:

```lua
runners = {
  mine = {
    start = function(proc, ctx) return handle end,
    stop = function(handle, grace_secs, ctx) end,
    alive = function(handle, ctx) return true end,
  },
}
```

`proc` is `{ env, name, cwd, run, vars, log }`. `run` is the shell command, `vars` is the table of resolved environment variables, and `log` is the path of the log file. Every runner must make the process output reach that file. Coxia does not pass the log file to anything else: the usual way is to pipe the output through `ctx.exe` with the arguments `__logpipe <log>`, as `coxia.proc.spawn` does, which prefixes each line with a millisecond timestamp.

`start` returns a handle, any JSON-compatible value, which Coxia stores in the env's state. `stop` receives the handle and the grace period in seconds. `alive` returns a boolean. All three must be safe to call when the process is already gone. A handle recorded by `coxia.proc.spawn` and `coxia.proc.identify` looks like `{ pgid, start_ticks }`.

## Service kinds

A kind describes a container (or a service that needs no container) and how to configure it.

```lua
kinds = {
  mine = {
    options = { port = "integer?" },
    contribution = { database = "string?", use = "string?" },
    owns = function(c) return c.database end,
    fragment = function(svc, ctx) return { image = "..." } end,
    ready = function(svc, ctx) return true end,
    apply = function(svc, c, ctx) end,
    reset = function(svc, c, ctx) end,
    snapshot = function(svc, c, ctx) return { note = "..." } end,
    restore = function(svc, c, ctx, saved) end,
    late_after = function(c) return { "api" } end,
    late = function(svc, c, ctx) end,
    exports = function(svc, c, ctx) return { url = "..." } end,
    summary = function(svc, c, ctx) return { "a line" } end,
    ready_timeout = 180,
  },
}
```

`svc` is `{ name, options, project, shared }`: the service's declared options, the compose project name, and whether it is shared. `c` is the env's contribution table. It is `nil` in `exports`, `late` and `summary` when the env contributes nothing, and in that case Coxia does not call `apply`. `ctx` is the context table above.

| Key | Required | Contract |
| --- | --- | --- |
| `options` | yes | Schema for the keys of the `service` call, besides `kind`, `shared` and `keep`. |
| `contribution` | no | Schema for what an env writes under the service's name. Without it, envs cannot contribute. A contribution that is exactly `{ use = "<env>" }` skips this schema and shares that env's setup. |
| `owns(c)` | no | Returns a name (a database, a realm) or `nil`. Two envs that own the same name on one service are an error. `coxia reset` shows this name for what it deletes, or the env name when the kind has no `owns` or it returns `nil`. |
| `fragment(svc, ctx)` | yes | Returns a compose service definition as a table, or `nil` for a kind with no container. Coxia validates it with `docker compose config`, writes it to a generated compose file and runs `docker compose up -d`. Named volumes such as `"data:/var/lib/data"` are prefixed with the service name and declared for you. Coxia escapes `$` in every string, so values reach the container literally. |
| `ready(svc, ctx)` | yes | Returns true when the service accepts work. Coxia polls it every second until the timeout, and stops early if the container exits. |
| `apply(svc, c, ctx)` | no | Configures the running service for one env's contribution (create a database, a realm). It must be safe to run again. |
| `reset(svc, c, ctx)` | no | Deletes the data that `c` owns in the running service, so that the next `apply` creates it from nothing. It must also forget what the plugin's store remembers about that data, such as seed hashes. `coxia reset` calls it only for contributions the env owns (not `{ use = ... }`), after `ready` and before `apply`. A kind without it is skipped by `coxia reset`. |
| `snapshot(svc, c, ctx)` | no | Writes the data that `c` owns into `ctx.snapshot_dir`, a folder Coxia created for this service. It may return a JSON-compatible table, which Coxia keeps in the snapshot's manifest and passes back to `restore`. `coxia snapshot save` calls it only for contributions the env owns, while the service is running. A kind without it is skipped by `coxia snapshot save`. |
| `restore(svc, c, ctx, saved)` | no | Replaces the data that `c` owns with what `ctx.snapshot_dir` holds. `saved` is what `snapshot` returned, or `nil`. `coxia snapshot restore` calls it after `ready` and before `apply`, for each service in the snapshot. |
| `late_after(c)` | no | Returns process names that must be ready before `late` runs. Each must be a process of the env. |
| `late(svc, c, ctx)` | no | Runs after `apply` and after the processes named by `late_after`. The postgres plugin loads seed files here. |
| `exports(svc, c, ctx)` | no | Returns a table of values. These are what a process's `vars` function sees under the service's name. |
| `summary(svc, c, ctx)` | no | Returns a list of lines for the end of `coxia up` output. |
| `ready_timeout` | no | Seconds to wait for `ready`. Default 180. A service can override it with its own `ready_timeout` option, which the kind must then declare in `options`. |
| `commands` | no | A table `{ <word> = { help = "text", run = function(args, svc, c, ctx) end } }`. Each one becomes `coxia <service> <word> ...` for every service of this kind. The name is a single word. `args` is the list of words after the command, `c` is the contribution of the chosen env, and `ctx.env` is the chosen env. When that contribution is `{ use = ... }`, the command runs for the owner env instead: `c` is the owner's contribution, `ctx.env` is the owner env and `svc.project` is its compose project. `print` goes to stdout. |

For one env, the container starts and becomes ready, `apply` runs, `exports` is read, the processes start (respecting `after`), and `late` runs once its processes are ready.

To call a program inside the container, use `coxia.compose.exec`. Owned services (not shared) need `{ env = ctx.env }`.

## The coxia Lua API

`coxia` is a global table. Functions marked "running" raise an error while a configuration file or a plugin is loading, and work once Coxia is running commands, hooks, runners and kinds. Paths that must be absolute are noted.

| Function | Availability | Description |
| --- | --- | --- |
| `coxia.API_VERSION` | always | The plugin API version, currently 1. |
| `coxia.plugin(table)` | always | Returns its argument and marks a plugin declaration. |
| `coxia.schema.opt(x)`, `coxia.schema.list(x)` | always | Build schemas, see above. |
| `coxia.json.encode(value)`, `coxia.json.decode(text)` | always | Converts to and from JSON. An empty Lua table encodes as `{}`. |
| `coxia.json.array(t?)` | always | Marks a table (a new one if omitted) as a JSON array, so an empty one encodes as `[]`. Returns the table. |
| `coxia.log.info(text)`, `coxia.log.warn(text)` | always | Prints `coxia: <text>` on stderr. |
| `coxia.render(path, vars?)` | always | Evaluates a Lua template and returns its string result. A relative path resolves against the config directory, and the file must be inside a folder Coxia may touch. The template sees `vars` as globals. |
| `coxia.exec(argv, opts?)` | running | Runs a program without a shell. `opts` has `cwd`, `env` (table) and `stdin` (string). Returns `{ code, stdout, stderr }`. |
| `coxia.exec_tty(argv)` | running | Runs a program with the terminal attached and returns its exit code. |
| `coxia.compose.exec(service, argv, opts?)` | running | Runs `argv` inside a service container. `opts` has `stdin`, `env` (the env name, required for a service that is not shared), `user` (passed to `docker compose exec --user`), `stdout_file` and `stdin_file`. `stdout_file` is an absolute path (created with mode 0600) that receives the command's stdout as a stream, and `result.stdout` is then `""`. `stdin_file` is an absolute path streamed as stdin, and it excludes `stdin`. Both paths follow the `coxia.fs` allowed locations. Returns `{ code, stdout, stderr }`. |
| `coxia.compose.exec_tty(service, argv, opts?)` | running | Like `coxia.compose.exec` with the terminal attached. `opts` has `env` and `user`. Returns the exit code. |
| `coxia.compose.cp(service, src, dest, opts?)` | running | Copies the host path `src` (inside the `coxia.fs` allowed locations) to `dest` in the service container, with `docker compose cp`. `opts` has `env`. Raises with compose's error on failure. |
| `coxia.http.request(opts)` | running | `opts` has `url` (required), `method`, `headers`, `json`, `form`, `body` and `timeout_secs` (default 30). Returns `{ status, body, json }`, where `json` is set when the response is JSON. On a network error returns `nil, message`. Loopback hosts never use a proxy. |
| `coxia.wait.poll(check, timeout_secs, interval_ms?)` | running | Calls `check` until it returns a truthy value or the time runs out. Returns true or false. The interval defaults to 500 ms. |
| `coxia.fs.read(path)`, `coxia.fs.write(path, content)` | running | Reads and writes files. `read` returns `nil` for a missing file. Allowed locations: the config directory, the state directory, every process `path`, every env's base directory (the matched directory for a rule instance), and the directory of every loaded config file. Paths are normalized first, so `..` and symlinks cannot leave those folders. |
| `coxia.hash.sha256(text)` | running | Returns the hex SHA-256 digest. |
| `coxia.zip.list(archive)` | running | Returns the entry names of a zip archive (a jar works too), in archive order. `archive` follows the `coxia.fs` allowed locations. |
| `coxia.zip.extract(archive, dest, prefix?)` | running | Writes the archive's entries into the folder `dest`, creating it. With `prefix`, only entries under that folder are written, with the prefix removed from their paths. Folders get mode 0755 and files 0644, and a file already at a target path is replaced. An entry with an absolute path or a `..` component, or a file with no name left after the prefix, fails the call before anything is written. Both paths follow the `coxia.fs` allowed locations. |
| `coxia.state.envs()` | running | Returns the sorted names of the envs that have a state file, that is the envs that are running or partly running. |
| `coxia.proc.spawn{ run, cwd, vars, log }` | running | Starts `run` with `sh` in a new process group and pipes its output to `log` with timestamps. Returns a handle. |
| `coxia.proc.alive(handle)` | running | True while a non-zombie member of the group is alive and the leader's start time still matches. |
| `coxia.proc.stop(handle, grace_secs)` | running | Sends TERM to the group, then KILL after the grace period. |
| `coxia.proc.identify(pid)` | running | Returns a handle for a process that leads its own process group. Returns `nil` for a missing pid, a zombie, or a pid that does not lead its group. |

`coxia.exec` and `coxia.http.request` give a plugin the same reach as your shell. Write plugins as you would write a script you run yourself.
