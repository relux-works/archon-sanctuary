# Local Instructions (`curator-session-host`)

## Axiloom Project Binding
- Bound in `.axiloom.json` to **`Swarma Session Host`** (`session-host`, `proj_pg3qxlk52nvedglyx4mlqix3di`) on `http://127.0.0.1:8080`.
- Per-project Config-as-Code: `~/.axiloom/config/projects/session-host/project.json`.
- Always orient first with `axiloom guide --with-status` and `axiloom validate --strict`.

## Temporary Workaround: Short Incremental Chunks (`tls: bad record MAC`)
Until local VPN/TUN (`utun233` / `sing-box`) stream drops (~25–37s) are fixed:
- Keep every single model turn short and fast (`< 15s` generation).
- Never write large files (`> 3–4 KB`) in a single `write_file` call; split into incremental chunks or small `edit_file` calls.
