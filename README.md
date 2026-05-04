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
scripts/install-netd-helper.sh
devenv up
```

The helper install prompts for sudo once and installs `.appdata/bin/aegis-netd-cap` with file capabilities. After that, `devenv up` starts Postgres, `aegis-netd`, the Orchestrator, Shim, and Web UI without needing an interactive sudo prompt inside process-compose logs. The Orchestrator and Shim are run through `cargo watch`.

Per-process logs are also written under `.appdata/logs/`:

- `.appdata/logs/netd.log`
- `.appdata/logs/orchestrator.log`
- `.appdata/logs/shim.log`
- `.appdata/logs/web.log`

Stop everything and remove Aegis TAP devices with:

```bash
scripts/stop-aegis.sh
```

That starts:

- Postgres on `127.0.0.1:5433`
- `aegis-netd` on `.appdata/run/aegis-netd.sock` for the Firecracker path
- Orchestrator on `127.0.0.1:8080`
- Shim on `127.0.0.1:19090`
- Vue dev server on `127.0.0.1:5173`

Useful commands:

```bash
aegis-check
aegis-dev
aegis-db-migrate
aegis-db-status
aegis-db-new add_table_name
aegis-db-reset
aegis-build-static-shim
aegis-update-rootfs
aegis-netd-install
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
- `AEGIS_LLM_PROVIDER`, default `mock`. Set to `command` to let the Orchestrator invoke the local DeepHat command adapter without exposing another port.
- `AEGIS_LLM_BASE_URL`, default `http://127.0.0.1:8000/v1`
- `AEGIS_LLM_MODEL`, default `DeepHat-V1-7B`
- `AEGIS_LLM_COMMAND`, default `scripts/deephat-agent-command.sh`
- `AEGIS_SHIM_URL`, default `http://127.0.0.1:19090`
- `AEGIS_NETD_SOCKET`, default `.appdata/run/aegis-netd.sock`
- `AEGIS_FIRECRACKER_BIN`, default `firecracker`
- `AEGIS_STAGE_KERNEL`, default `stage/kernels/vmlinux`
- `AEGIS_STAGE_ROOTFS`, default `stage/rootfs/kali-aegis.ext4`
- `AEGIS_SESSION_TIMEOUT_MINUTES`, default `60`

## LLM Runtime

The preferred local path is Orchestrator-owned command execution, which avoids exposing another TCP port:

```bash
scripts/setup-llm-python.sh
AEGIS_LLM_PROVIDER=command AEGIS_LLM_COMMAND=scripts/deephat-agent-command.sh devenv up
```

The command adapter reads a JSON prompt on stdin, loads `models/DeepHat-V1-7B`, and writes the agent JSON plan on stdout. `scripts/setup-llm-python.sh` installs CPU PyTorch plus Transformers into the project `.venv`.

The optional server path is still available when `AEGIS_LLM_PROVIDER=openai-compatible`.

The provided DeepHat HuggingFace model can be served locally with:

```bash
python3 scripts/deephat-openai-server.py --model-path models/DeepHat-V1-7B --port 8000
```

That script requires Python packages `torch` and `transformers`. If you prefer vLLM, Text Generation Inference, or another local server, expose `/v1/chat/completions` and use:

```bash
AEGIS_LLM_PROVIDER=openai-compatible
AEGIS_LLM_BASE_URL=http://127.0.0.1:8000/v1
AEGIS_LLM_MODEL=DeepHat-V1-7B
```

The web UI sends tasks to `/api/sessions/:id/agent/messages`. The Orchestrator builds the policy prompt, asks the LLM for a JSON command plan, policy-checks commands, executes them through the Shim, and records events.

Static Shim/rootfs workflow:

```bash
devenv shell scripts/build-static-shim.sh
devenv shell scripts/update-rootfs-shim.sh
```

`update-rootfs-shim.sh` mounts `stage/rootfs/kali-aegis.ext4` and therefore needs interactive sudo or a narrow passwordless sudo rule for the mount/install/umount operations.

In `mock` mode, `devenv up` starts a local Shim on `127.0.0.1:19090`. In `firecracker` mode, the Orchestrator reserves a per-session stage slot, asks `aegis-netd` to create TAP/firewall state, starts Firecracker through the Rust API client, waits for the guest Shim, sends the uploaded OpenVPN profile, and tears the stage down when the session stops.

## Security Model

The LLM is not trusted as a security boundary. Scope must be enforced by the Orchestrator, Shim, VM networking, tunnel routing, firewall rules, and audit policy. See `docs/security.md`.
