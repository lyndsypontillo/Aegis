# Aegis Architecture

## System Overview

```mermaid
flowchart TD
    User["Customer"] --> Web["Vue TypeScript Web App"]
    Admin["Admin"] --> Web
    Web --> Orchestrator["Rust Axum Orchestrator"]
    Orchestrator --> Store["Persistent Store"]
    Orchestrator --> StageManager["Stage Manager"]
    Orchestrator --> Llm["DeepHat Runtime / OpenAI-compatible Adapter"]
    StageManager --> Vm["Firecracker Kali Stage"]
    Vm --> Shim["Aegis Shim"]
    Shim --> Vpn["OpenVPN Tunnel"]
    Shim --> Tools["MCP Tool Surface"]
    Vpn --> CustomerNet["Customer Network"]
    Llm --> Tools
```

## Runtime Boundaries

- The Orchestrator is the source of truth for users, sessions, stages, policy, audit logs, and reports.
- Each active customer session maps to one disposable stage.
- Each stage runs a Shim service inside a Firecracker VM.
- OpenVPN runs inside the Kali Stage, managed by the Shim. The Orchestrator stores tunnel metadata and sends tunnel material to the Shim, but it does not run OpenVPN locally.
- The LLM returns a structured command plan. The Orchestrator policy-checks it, executes allowed commands through the Shim, and records events.
- Bounded one-shot command output is recorded as agent observations and fed back into later LLM turns. Interactive tools require a separate PTY-backed workflow; see `docs/interactive-commands.md`.
- OpenVPN is the first tunnel type; the data model keeps tunnel type extensible.

## MVP Flow

1. User creates a session.
2. User uploads an OpenVPN profile.
3. Orchestrator records the tunnel profile metadata and tunnel material.
4. Orchestrator provisions a Firecracker VM and asks `aegis-netd` to prepare TAP/firewall state.
5. Shim starts inside Kali, receives the tunnel material, connects OpenVPN, and registers health/tool capabilities.
6. User submits an agent task.
7. Orchestrator sends session context and policy to the DeepHat adapter.
8. Orchestrator executes approved tool calls through the Shim and returns observations to the UI.
9. Session ends by user action, timeout, failure, or admin termination.

## Next Integration Points

- Add SSE/WebSocket event streaming.
- Add durable artifact and report storage.
- Add full admin UI and RBAC enforcement.
