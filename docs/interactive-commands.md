# Interactive Command Compatibility

Project Aegis supports bounded one-shot shell commands through the Shim `/mcp/shell` endpoint. Tools such as `telnet`, `ssh`, `ftp`, database CLIs, and `msfconsole` use a different execution model: a long-lived PTY session with explicit input/output streaming, auditing, and teardown.

## Goals

- Keep one-shot commands as the default path for automated LLM assessment.
- Support operator-approved interactive tools without blocking an agent turn forever.
- Stream terminal output to the Web UI and store transcripts for audit.
- Kill every interactive process when a session is paused, timed out, terminated, or the Stage is destroyed.
- Keep the Orchestrator as the policy and lifecycle owner; the Shim only owns Stage-local process execution.

## Runtime Shape

1. The Orchestrator asks the Shim to create an interactive process.
2. The Shim starts the command under a PTY, records a Stage-local session id, and returns it.
3. The Orchestrator exposes a WebSocket channel for UI attach/detach.
4. The UI sends keystrokes/input frames to the Orchestrator; the Orchestrator forwards them to the Shim.
5. The Shim streams PTY output frames back to the Orchestrator.
6. The Orchestrator writes transcript chunks to durable audit storage and forwards them to the UI.
7. The Orchestrator closes the PTY on explicit stop, idle timeout, session pause, stage teardown, or policy violation.

## Shim API

- `POST /mcp/interactive/sessions`
  - Request: `{ "command": "telnet 10.8.0.25 23", "purpose": "...", "timeout_seconds": 900, "idle_timeout_seconds": 120 }`
  - Response: `{ "id": "...", "status": "running" }`
- `POST /mcp/interactive/sessions/{id}/input`
  - Request: `{ "data": "help\n" }`
- `GET /mcp/interactive/sessions/{id}/output?cursor=...`
  - Response: `{ "cursor": 123, "frames": [{ "stream": "pty", "data": "...", "time": "..." }] }`
- `DELETE /mcp/interactive/sessions/{id}`
  - Terminates the process group and closes the PTY.

The Orchestrator polls Shim output while the browser uses the existing session WebSocket. A later iteration can replace Shim polling with a Shim-to-Orchestrator WebSocket.

## Policy

- Interactive commands are not auto-run from ordinary LLM plans.
- The model may propose an interactive session, but the Orchestrator must surface it as a separate action requiring operator approval.
- Supported operator workflows include commands such as `telnet TARGET PORT`, `nc -nv TARGET PORT`, `ftp TARGET`, `smbclient`, and `msfconsole -q`.
- No listener mode is allowed by default (`nc -l`, `socat ... LISTEN`, Metasploit handlers).
- Every session has an idle timeout, max runtime, and transcript limit.
- PTY process groups must be killed during pause/timeout/admin terminate before the Stage disk is deleted.

## UI

- Keep normal chat as the primary interface.
- Show interactive sessions as attachable terminal panels under the assistant's "Thinking" area or a dedicated "Terminal" tab.
- The assistant can summarize transcript observations, but raw terminal output remains visible and downloadable from audit history.
- A detached terminal keeps running only until its configured idle/runtime timeout.

## Implemented

- Shim PTY sessions are exposed under `/mcp/interactive/sessions`.
- Orchestrator REST and WebSocket flows create/input/stop terminals and record transcript chunks.
- The Vue chat UI includes a terminal workbench with attach, output streaming, input, and stop controls.
- Session pause, timeout, stale-stage reconciliation, and admin termination close running terminals before Stage teardown.
- The Kali rootfs build installs `util-linux` so the Shim can use `script -qfec` for PTY allocation.

## Remaining Steps

1. Extend the LLM schema with `interactive_proposals` while keeping `commands` for bounded one-shot commands.
2. Add richer terminal controls for raw keypress mode, window sizing, and transcript export.
3. Consider replacing `script -qfec` with a Rust PTY crate if we need finer process-group control than the Kali `script` utility provides.
