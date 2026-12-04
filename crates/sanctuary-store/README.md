# sanctuary-store

`SessionStore::open` requires an absolute private directory and owns an exclusive,
nonblocking `host.lock` flock until drop. `read` returns `None` only for a fresh
lock without state; an existing lock without state is `state_missing`.

Writes check integrity and capacity before creating a durable `state.pending`,
then sync a private temporary file, atomically rename it, sync the directory,
remove the marker and sync the directory again. Failed transactions retain the
marker. Oversized interactive queues are refused without eviction; the host/core
must authorize removal of undelivered items.

`is_lock_held` probes without creating or unlinking lockfiles. A `false` result is
only an observation: callers must acquire and retain the lock before reclaiming
sockets. No API here removes `host.lock` or signals stored PIDs.

The crate also persists `config.json`, dual-prefix `selection.env` and
`frozen-tmux.json`, and resolves home/session/shared-socket paths. Tests inject
environment and shared roots and use `tempfile::tempdir()` exclusively.

Go verification (on a machine with Go 1.25.5 or later):

```sh
SANCTUARY_GO=/path/to/go cargo test -p sanctuary-store --test go_reference -- --ignored --nocapture
```

The oracle creates a Go compiler overlay and fixtures inside a Rust tempdir;
it does not modify Go sources. It invokes the actual private `digestNoticeMode`
and Go `store.read`, checks eight digests, 18 schemas, pretty protocol checkpoints,
selection environment bytes and a Go-to-Rust-to-Go-compatible state round trip.
