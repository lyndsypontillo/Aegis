# Aegis Security Model

## Core Principle

The LLM is an untrusted operator. The system prompt can instruct behavior, but it must not be relied on as an enforcement boundary.

## Required Enforcement Layers

- Orchestrator policy checks for session ownership, role, stage state, tool access, and approved scope.
- Shim policy checks before any command execution or tunnel operation.
- VM-level network egress controls.
- Tunnel-only routing for assessment traffic from inside the Kali Stage.
- Firewall deny rules for destinations outside the approved customer scope.
- Timeouts and output limits on every tool call.
- Immutable audit records for user, admin, agent, and shim activity.

## Dangerous Operations

Manual commands, destructive scans, credential handling, exploit attempts, and long-running operations should eventually require explicit policy classes:

- `allowed`
- `requires_customer_approval`
- `requires_admin_approval`
- `blocked`

The initial Shim defaults shell execution to disabled unless `AEGIS_ENABLE_SHELL=1`.

## Data Handling

- Tunnel files must be encrypted at rest.
- Tunnel files should be destroyed after session expiry unless retention is explicitly configured.
- Logs must avoid storing secrets from uploaded profiles.
- Artifacts should be scoped by organization and session.
- Admin actions must be recorded with actor identity, timestamp, target, and reason.

## Tunnel Ownership

OpenVPN runs inside the Kali Stage. The Orchestrator stores tunnel metadata and encrypted tunnel material, but the Shim is responsible for:

- Writing the tunnel profile into stage-local temporary storage.
- Connecting and disconnecting OpenVPN.
- Reporting tunnel status and route health.
- Enforcing that assessment traffic exits only through the tunnel.
- Cleaning up tunnel material when the session ends.
