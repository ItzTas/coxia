# JSON output

Every command that takes `--json` prints one JSON document on stdout, with `"version": 1` as a top-level field. The one exception is `coxia logs --json`, which prints one document per line. Warnings and errors still go to stderr as plain text, and the exit code means the same thing as without `--json` (see the README).

When a command fails, stdout is empty, the message goes to stderr, and the exit code is 1 or 2. A failing `after_up` or `after_down` hook is the one exception: `up`, `down`, `reset` and `snapshot restore` still print their document, the hook errors go to stderr, and the exit code is 1. For `reset` and `snapshot restore` this includes the hooks of envs that `--force` stopped.

Do not rely on key order. A field that can be absent is `null`, except where noted.

## Node ids

Nodes in `up`, `down` and `status` have an `id`:

| Id | Meaning |
| --- | --- |
| `process:<name>@<env>` | A process. |
| `service:<name>` | A service container, or a service whose kind has no container. |

## Node status

`status` is one of `"starting"`, `"ready"`, `"stopped"`, `"failed"`.

## coxia up

```json
{
  "version": 1,
  "env": "shop",
  "nodes": [
    { "id": "process:api@shop", "status": "ready", "runner": "background", "url": "http://localhost:8080" },
    { "id": "service:postgres", "status": "ready", "runner": null, "url": null }
  ],
  "summary": ["users: admin/admin"]
}
```

`nodes` lists the processes and services that `up` started, in start order. Each has status `ready`. `runner` is null for services. `summary` holds the lines plugins add (for example the Keycloak users) and is `[]` when there are none.

If an `after_up` hook fails, the document is still printed and the exit code is 1.

## coxia down

```json
{
  "version": 1,
  "env": "shop",
  "nodes": [
    { "id": "process:web@shop", "status": "stopped", "runner": "background", "url": null }
  ],
  "kept": [
    { "id": "service:postgres", "held_by": ["other-env"], "keep": false }
  ],
  "summary": []
}
```

`nodes` are what was stopped, in stop order, with status `stopped`. `kept` lists shared services left running: `held_by` names the envs still using them, and `keep` is true when the service sets `keep = true`. `summary` is always `[]`. An env that was started only to serve this one and stopped with it gets its own entries in `nodes`.

## coxia reset

```json
{
  "version": 1,
  "env": "shop",
  "nodes": [
    { "id": "service:postgres", "status": "ready", "runner": null, "url": null },
    { "id": "process:api@shop", "status": "ready", "runner": "background", "url": null }
  ],
  "summary": [],
  "reset": [
    { "service": "postgres", "kind": "postgres", "name": "shop" }
  ],
  "skipped": [
    { "service": "mail", "reason": "kind `mailpit` has no reset" }
  ],
  "stopped_dependants": ["shop-feature"]
}
```

The `coxia up` document, plus three lists. `reset` holds the contributions whose data was deleted, sorted by service: `kind` is the service's kind and `name` is what the kind's `owns` returns (the env name when it has none). `skipped` holds the env's contributions that were left alone, with the reason: a `{ use = ... }` contribution or a kind without `reset`. It is `[]` with `--service`. `stopped_dependants` names the envs that `--force` stopped and did not bring back up, and is `[]` otherwise.

## coxia snapshot save

```json
{
  "version": 1,
  "snapshot": {
    "name": "antes",
    "env": "shop",
    "created_at_ms": 1765800000000,
    "services": [
      { "service": "postgres", "kind": "postgres", "owned": "shop", "image": "postgres:19", "bytes": 48213 }
    ],
    "bytes": 48213
  },
  "skipped": [
    { "service": "keycloak", "reason": "kind `keycloak` has no snapshot" }
  ]
}
```

`snapshot` describes what was saved. `created_at_ms` is milliseconds since the Unix epoch. In `services`, `owned` is the name the kind's `owns` returns (the env name when it has none), `image` is the service's `image` option or `null`, and `bytes` is the size of that service's folder. The top-level `bytes` is their sum. `skipped` lists the contributions left out, with the reason: a `{ use = ... }` contribution or a kind without `snapshot`.

## coxia snapshot restore

```json
{
  "version": 1,
  "env": "shop",
  "nodes": [
    { "id": "service:postgres", "status": "ready", "runner": null, "url": null },
    { "id": "process:api@shop", "status": "ready", "runner": "background", "url": null }
  ],
  "summary": [],
  "snapshot": "antes",
  "restored": [
    { "service": "postgres", "kind": "postgres", "name": "shop" }
  ],
  "stopped_dependants": []
}
```

The `coxia up` document, plus `snapshot` (the name), `restored` (the services whose data was replaced, sorted by service, shaped like the `reset` list of `coxia reset`) and `stopped_dependants` (the envs that `--force` stopped and did not bring back up, `[]` otherwise).

## coxia snapshot list

```json
{
  "version": 1,
  "env": "shop",
  "snapshots": [
    {
      "name": "antes",
      "env": "shop",
      "created_at_ms": 1765800000000,
      "services": [
        { "service": "postgres", "kind": "postgres", "owned": "shop", "image": "postgres:19", "bytes": 48213 }
      ],
      "bytes": 48213
    }
  ]
}
```

`snapshots` is sorted by creation time, oldest first. Each entry has the shape of `snapshot` in `coxia snapshot save`. It is `[]` when the env has none.

## coxia snapshot rm

```json
{ "version": 1, "env": "shop", "removed": "antes" }
```

## coxia status

```json
{
  "version": 1,
  "envs": [
    {
      "env": "shop",
      "nodes": [
        { "id": "process:api@shop", "status": "ready", "runner": "background", "url": null, "alive": true }
      ]
    }
  ]
}
```

`alive` is true or false for processes and containers. It is `null` for a service kind that has no container, and for a process whose runner comes from a plugin that is no longer loaded. Such a process keeps its recorded status. A node recorded as `ready` or `starting` whose process or container is gone is reported as `stopped`. With an env argument that has no recorded state, the env appears with `"nodes": []`.

## coxia list

```json
{
  "version": 1,
  "envs": [
    { "name": "shop-web", "groups": ["shop"], "running": false, "here": true, "rule": null },
    { "name": "kc-theme:shop-keycloak", "groups": [], "running": true, "here": true, "rule": "kc-theme" }
  ]
}
```

`running` is true when the env has any node that is not stopped in its state file. `here` is true when the env's `applies` patterns match the current directory, or, for an instance, when the current directory is inside its matched directory. `rule` is the name of the rule an instance comes from and `null` for other envs. With `--json` there is no `live` field; it appears only in the entries a `--format` function receives.

## coxia plugins

```json
{
  "version": 1,
  "plugins": [
    {
      "name": "tmux",
      "source": "builtin",
      "provides": {
        "runners": ["tmux"],
        "kinds": [],
        "commands": ["tmux attach"],
        "formats": ["tmux-status"],
        "hooks": ["before_up", "after_down"]
      }
    }
  ]
}
```

`source` is `"builtin"` or the path of the plugin folder. Plugins are listed in load order.

## coxia logs

Each log line becomes one JSON line:

```json
{"version":1,"source":"api","ts_ms":1796739071568,"line":"hello"}
```

`source` is the process or service name. `ts_ms` is the Unix time in milliseconds, or `null` for a line that carries no timestamp. Output has no color, and `--timestamps` is ignored.

## coxia exclude

```json
{ "version": 1, "added": ["/.coxia.lua", "/.env.local"] }
```

`added` holds the patterns written to `.git/info/exclude` this time, anchored to the repository root. It is `[]` when everything was already there.

## coxia allow and coxia deny

```json
{ "version": 1, "path": "/home/me/code/shop-api/.coxia.lua", "trusted": true }
```

`path` is the resolved file. `trusted` is true for `allow` and false for `deny`.

## coxia <keycloak service> token

```json
{ "version": 1, "token": { "access_token": "eyJ...", "expires_in": 300, "token_type": "Bearer" } }
```

`token` is the token endpoint's whole response, so its fields depend on the realm and the client.
