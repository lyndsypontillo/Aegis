# Stage Environment Setup

The local dev shell installs the tools needed to build the Stage path, but real Firecracker execution depends on host capabilities that cannot be faked in application code.

## Required Host Capabilities

Run:

```bash
aegis-stage-check
```

You need:

- `/dev/kvm` present.
- Your user able to read/write `/dev/kvm`, usually by being in the `kvm` group.
- Firecracker available in the dev shell.
- OpenVPN available in the dev shell for building and testing the Kali Stage image. At runtime, OpenVPN runs inside the Stage, not in the Orchestrator process.
- Permission to create TAP devices and configure routes/firewall rules. This usually requires root or a privileged helper.

## Required Stage Assets

Before the Orchestrator can start real stages, provide:

- A Linux kernel image usable by Firecracker, with `CONFIG_TUN=y` built in. A `/dev/net/tun` node is not enough; OpenVPN will fail with `open: No such device` if the kernel lacks the TUN driver.
- A Kali-based root filesystem image.
- A known rootfs login/init path for launching the Aegis Shim.
- OpenVPN installed inside the Kali root filesystem.
- A Shim service unit or init hook inside the Kali root filesystem.
- A networking plan:
  - host TAP interface name pattern
  - guest IP range
  - host-side control-plane route to the Shim
  - guest-side tunnel-only routing rules after OpenVPN connects
  - firewall deny policy for non-tunnel traffic

Suggested local layout:

```text
stage/
  kernels/
    vmlinux
  rootfs/
    kali-aegis.ext4
  firecracker/
    machine-template.json
```

## Security Requirements

For production, the Stage must enforce scope outside the LLM:

- Default-deny egress from the VM.
- The Shim inside Kali owns OpenVPN connect/disconnect.
- Only route assessment traffic through the customer tunnel from inside the Stage.
- Drop traffic to destinations outside the approved session scope.
- Keep Shim control traffic separate from assessment traffic.
- Destroy VM state after session timeout or termination.

## Current Implementation Status

The repository currently includes:

- A Shim mock HTTP/MCP-style surface.
- Orchestrator state transitions for stage provisioning.
- Per-session Firecracker stage allocation. Each active session gets a stage slot, TAP device, guest IP, and Shim URL.
- Rust-owned Firecracker lifecycle through the Firecracker API socket. The shell runner is no longer the active path.
- `aegis-netd`, a small root daemon that owns TAP lifecycle and per-stage nftables scaffolding.
- Shim-owned OpenVPN lifecycle control inside Kali.
- `scripts/build-static-shim.sh` for producing a musl static Shim.
- `scripts/update-rootfs-shim.sh` for replacing `/usr/local/bin/aegis-shim` inside `stage/rootfs/kali-aegis.ext4`.
- `scripts/start-aegis.sh` and `scripts/stop-aegis.sh` for starting/stopping the full local stack.

## Updating The Shim In The RootFS

Build and install a static Shim into the provided Kali rootfs:

```bash
devenv shell scripts/update-rootfs-shim.sh
```

The script builds:

```text
target/x86_64-unknown-linux-musl/release/aegis-shim
```

Then mounts:

```text
stage/rootfs/kali-aegis.ext4
```

and installs the Shim at:

```text
/usr/local/bin/aegis-shim
```

This operation requires mount privileges. Run it from an interactive shell where `sudo` can prompt, or configure a narrow passwordless sudo rule for the rootfs mount/install/umount commands.

## Checking The Stage Kernel

OpenVPN runs inside the Stage and requires a guest kernel with built-in TUN/TAP support. Check the configured kernel with:

```bash
aegis-kernel-check
```

If this fails, provide a Firecracker-compatible x86_64 `vmlinux` built with `CONFIG_TUN=y`, then install it with:

```bash
KERNEL_PATH=/path/to/vmlinux scripts/prepare-firecracker-assets.sh
```

Or build one from upstream Linux sources inside the devenv:

```bash
aegis-kernel-build
```

This writes `stage/kernels/vmlinux` and runs the same TUN validation. It downloads Linux sources on first run and can take several minutes.

## What I Need Next

To run real Stage boot/teardown reliably, provide or approve creation of:

- `stage/kernels/vmlinux`: Firecracker-compatible Linux kernel.
- `stage/rootfs/kali-aegis.ext4`: Kali rootfs with:
  - `openvpn`
  - the Aegis Shim binary or a predictable install path
  - a systemd unit, init script, or kernel boot arg that starts the Shim
- Permission model for network setup:
  - `scripts/start-aegis.sh` prompts for sudo once and starts `aegis-netd`
  - Orchestrator talks to `aegis-netd` over `AEGIS_NETD_SOCKET`

## Local Firecracker Smoke Run

Start the full local stack:

```bash
scripts/start-aegis.sh
```

Stop the stack and remove Aegis TAP devices:

```bash
scripts/stop-aegis.sh
```

Slot networking is deterministic. For `STAGE_SLOT=1` this uses:

```text
host TAP: ag1
host IP: 172.30.0.5/30
guest IP: 172.30.0.6
guest Shim: http://172.30.0.6:19090
```

The Orchestrator reserves the first free slot from Postgres when a session starts. In Firecracker mode it asks `aegis-netd` to create the TAP/firewall state, spawns Firecracker, configures the VM through the Firecracker API socket, waits for Shim health, and sends the uploaded OpenVPN profile to the Shim.

The Orchestrator defaults to:

```text
AEGIS_STAGE_PROVIDER=mock
AEGIS_NETD_SOCKET=.appdata/run/aegis-netd.sock
AEGIS_FIRECRACKER_BIN=firecracker
AEGIS_STAGE_KERNEL=stage/kernels/vmlinux
AEGIS_STAGE_ROOTFS=stage/rootfs/kali-aegis.ext4
AEGIS_MAX_STAGE_SLOTS=1024
```

`aegis-netd` enables host IPv4 forwarding, installs per-stage NAT, and installs a per-stage nftables forward chain. On NixOS hosts with `inet nixos-fw rpfilter-allow`, netd also adds a scoped per-stage TAP allowance so reverse-path filtering does not drop Stage bootstrap traffic before the forward chain. The Orchestrator resolves hostname OpenVPN `remote` entries on the host and sends the Stage a profile with the resolved IP, allowing netd to permit only the VPN endpoint and drop other forwarded guest traffic during tunnel bootstrap.
