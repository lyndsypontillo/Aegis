# Project Aegis

Project Aegis is a cybersecurity AI agent SaaS for controlled, auditable security assessment sessions.

The initial implementation is a monorepo with:

- `apps/web`: Vue 3 + TypeScript customer/admin interface.
- `crates/orchestrator`: Rust/Axum backend API that owns sessions, stage lifecycle, RBAC, telemetry, and audit state.
- `crates/netd`: small privileged host daemon that owns per-stage TAP and nftables lifecycle.
- `crates/shim`: Rust/Axum stage-side service intended to run inside the Kali Stage. It exposes controlled MCP-style tools, owns OpenVPN connect/disconnect inside the Stage, reports tunnel status, and enforces command policy.
- `docs`: architecture and security notes.

## Local Development

Backend:

```powershell
cargo run -p aegis-orchestrator
```

Shim mock:

```powershell
cargo run -p aegis-shim
```

The Shim mock listens on `127.0.0.1:19090` by default. Set `AEGIS_SHIM_PORT` to override it.
In production, the Shim runs inside the Kali Stage and owns OpenVPN connect/disconnect.

Frontend:

```powershell
cd apps/web
npm install
npm run dev
```

The current backend stores MVP state in Postgres. Firecracker orchestration, stage-side OpenVPN control through the Shim, and the agent loop are wired for local MVP runs.

## Nix Dev Environment

This repo uses `devenv`.

For interactive Firecracker-mode development with Rust watchers and Vite, run:

```bash
aegis-start
```

`aegis-start` prepares the netd helper/rootfs, stops any stale detached LLM server from older runs, then hands off to `devenv up`. The helper install prompts for sudo once and installs `.appdata/bin/aegis-netd-cap` with file capabilities. After that, `devenv up` starts Postgres, the GPU-backed DeepHat server, `aegis-netd`, the Orchestrator, Shim, and Web UI without needing an interactive sudo prompt inside process-compose logs. The Orchestrator and Shim are run through `cargo watch`.

Per-process logs are also written under `.appdata/logs/`:

- `.appdata/logs/netd.log`
- `.appdata/logs/orchestrator.log`
- `.appdata/logs/llm.log`
- `.appdata/logs/shim.log`
- `.appdata/logs/web.log`

Stop everything and remove Aegis TAP devices with:

```bash
scripts/stop-aegis.sh
```

That starts:

- Postgres on `127.0.0.1:5433`
- `aegis-netd` on `.appdata/run/aegis-netd.sock` for the Firecracker path
- DeepHat OpenAI-compatible server on `127.0.0.1:8000`
- Orchestrator on `127.0.0.1:8080`
- Shim on `127.0.0.1:19090`
- Vue dev server on `127.0.0.1:5173`

Useful commands:

```bash
aegis-check
aegis-dev
aegis-llm-start
aegis-llm-stop
aegis-db-migrate
aegis-db-status
aegis-db-new add_table_name
aegis-db-reset
aegis-build-static-shim
aegis-update-rootfs
aegis-netd-install
aegis-kernel-check
aegis-kernel-build
aegis-stage-network
aegis-run-stage
aegis-db-reset
aegis-stage-check
```

Create users from the shell. There is no public signup flow:

```bash
scripts/create-admin-user.sh admin@example.com 'change-this-password'
scripts/create-user.sh analyst@example.com 'change-this-password'
```

The web login page accepts only admin-created users. Admin navigation is hidden for non-admin users and admin APIs require an admin bearer token.

Database migrations are managed with SQLx:

```bash
aegis-db-status
aegis-db-migrate
aegis-db-new describe_change
aegis-db-reset
```

`aegis-db-reset` drops and recreates the public schema, then reapplies all migrations.

The Orchestrator reads:

- `DATABASE_URL`, default `postgres://aegis:aegis@127.0.0.1:5433/aegis`
- `AEGIS_MODEL_PATH`, default `models/DeepHat-V1-7B`
- `AEGIS_LLM_PROVIDER`, default `mock`. The dev environment sets this to `openai-compatible` and starts the local DeepHat server under `devenv up`.
- `AEGIS_LLM_BASE_URL`, default `http://127.0.0.1:8000/v1`
- `AEGIS_LLM_DEVICE`, dev default `cuda`
- `AEGIS_LLM_DTYPE`, dev default `auto`
- `AEGIS_LLM_MODEL`, default `DeepHat-V1-7B`
- `AEGIS_LLM_COMMAND`, default `scripts/deephat-agent-command.sh`
- `AEGIS_SHIM_URL`, default `http://127.0.0.1:19090`
- `AEGIS_NETD_SOCKET`, default `.appdata/run/aegis-netd.sock`
- `AEGIS_FIRECRACKER_BIN`, default `firecracker`
- `AEGIS_STAGE_KERNEL`, default `stage/kernels/vmlinux`
- `AEGIS_STAGE_ROOTFS`, default `stage/rootfs/kali-aegis.ext4`
- `AEGIS_SESSION_TIMEOUT_MINUTES`, default `60`
- `AEGIS_DELETE_SESSION_DISK_ON_PAUSE`, default `true`; deletes the per-session Firecracker `rootfs.ext4` copy when a session is paused so resume starts from a fresh VM.
- `AEGIS_OPENVPN_CONNECT_TIMEOUT_SECONDS`, Stage Shim default `45`

## LLM Runtime

The preferred local path is the DeepHat process managed by `devenv up`.
It loads `models/DeepHat-V1-7B` once on the RTX 4090 instead of loading it during each agent turn:

```bash
scripts/setup-llm-python.sh
aegis-start
```

`devenv up` starts `scripts/run-llm-server.sh`, exposes `http://127.0.0.1:8000/health`, and writes logs to `.appdata/logs/llm.log`.
`aegis-llm-start` and `aegis-llm-stop` remain available for manual standalone model debugging.
On this development machine the intended path is CUDA inference on the RTX 4090. `scripts/setup-llm-python.sh` defaults to CUDA PyTorch wheels; use `AEGIS_LLM_TORCH_FLAVOR=cpu` only for CPU fallback.
If you prefer vLLM, Text Generation Inference, or another local server, expose `/v1/chat/completions` and use:

```bash
AEGIS_LLM_PROVIDER=openai-compatible
AEGIS_LLM_BASE_URL=http://127.0.0.1:8000/v1
AEGIS_LLM_MODEL=DeepHat-V1-7B
```

The web UI sends agent tasks over `/api/sessions/:id/ws`, avoiding long browser HTTP requests while the LLM and stage commands run. The Orchestrator builds the policy prompt, asks the LLM for a JSON command plan, policy-checks commands, executes them through the Shim, and records events. The HTTP `/api/sessions/:id/agent/messages` endpoint remains available as a fallback.

Static Shim/rootfs workflow:

```bash
devenv shell scripts/build-static-shim.sh
devenv shell scripts/update-rootfs-shim.sh
```

`update-rootfs-shim.sh` mounts `stage/rootfs/kali-aegis.ext4` and therefore needs interactive sudo or a narrow passwordless sudo rule for the mount/install/umount operations.

In `mock` mode, `devenv up` starts a local Shim on `127.0.0.1:19090`. In `firecracker` mode, the Orchestrator reserves a per-session stage slot, asks `aegis-netd` to create TAP/firewall state, starts Firecracker through the Rust API client, waits for the guest Shim, sends the uploaded OpenVPN profile, and tears the stage down when the session stops.

## Security Model

The LLM is not trusted as a security boundary. Scope must be enforced by the Orchestrator, Shim, VM networking, tunnel routing, firewall rules, and audit policy. See `docs/security.md`.
