{
  pkgs,
  lib,
  config,
  inputs,
  ...
}:

let
  databaseUrl = "postgres://aegis:aegis@127.0.0.1:5433/aegis";
  rustToolchain = inputs.fenix.packages.${pkgs.system}.combine [
    inputs.fenix.packages.${pkgs.system}.stable.cargo
    inputs.fenix.packages.${pkgs.system}.stable.rustc
    inputs.fenix.packages.${pkgs.system}.stable.rustfmt
    inputs.fenix.packages.${pkgs.system}.stable.rust-src
    inputs.fenix.packages.${pkgs.system}.targets.x86_64-unknown-linux-musl.stable.rust-std
  ];
in
{
  env = {
    DATABASE_URL = databaseUrl;
    AEGIS_MODEL_PATH = "models/DeepHat-V1-7B";
    AEGIS_LLM_PROVIDER = "openai-compatible";
    AEGIS_LLM_BASE_URL = "http://127.0.0.1:8000/v1";
    AEGIS_LLM_HOST = "127.0.0.1";
    AEGIS_LLM_PORT = "8000";
    AEGIS_LLM_DEVICE = "cuda";
    AEGIS_LLM_DTYPE = "auto";
    AEGIS_LLM_TEMPERATURE = "0";
    AEGIS_LLM_MAX_TOKENS = "768";
    AEGIS_LLM_STARTUP_TIMEOUT = "900";
    AEGIS_LLM_MODEL = "DeepHat-V1-7B";
    AEGIS_LLM_COMMAND = "scripts/deephat-agent-command.sh";
    AEGIS_STAGE_PROVIDER = "firecracker";
    AEGIS_SHIM_URL = "http://127.0.0.1:19090";
    AEGIS_SHIM_PORT = "19090";
    AEGIS_STAGE_SHIM_PORT = "19090";
    AEGIS_NETD_SOCKET = ".appdata/run/aegis-netd.sock";
    AEGIS_NETD_HELPER = ".appdata/bin/aegis-netd-cap";
    AEGIS_FIRECRACKER_BIN = "firecracker";
    AEGIS_STAGE_KERNEL = "stage/kernels/vmlinux";
    AEGIS_STAGE_ROOTFS = "stage/rootfs/kali-aegis.ext4";
    AEGIS_STAGE_WORK_DIR = ".stage-work/firecracker";
    AEGIS_MAX_STAGE_SLOTS = "1024";
    AEGIS_SESSION_TIMEOUT_MINUTES = "60";
    AEGIS_DELETE_SESSION_DISK_ON_PAUSE = "true";
    LD_LIBRARY_PATH = lib.makeLibraryPath [
      pkgs.stdenv.cc.cc.lib
    ];
    RUST_LOG = "aegis_orchestrator=info,aegis_netd=info,aegis_shim=info,tower_http=info,sqlx=warn";
  };

  packages = with pkgs; [
    bc
    bison
    curl
    cargo-watch
    elfutils
    firecracker
    flex
    git
    libcap
    iproute2
    iptables
    jq
    nftables
    nodejs_24
    openvpn
    openssl
    perl
    pkg-config
    postgresql_16
    qemu
    python312
    rustToolchain
    rust-analyzer
    stdenv.cc.cc.lib
    pkgsCross.musl64.stdenv.cc
    socat
    sqlx-cli
    uv
    xz
  ];


  env.CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER = "x86_64-unknown-linux-musl-gcc";

  services.postgres = {
    enable = true;
    package = pkgs.postgresql_16;
    listen_addresses = "127.0.0.1";
    port = 5433;
    initialDatabases = [
      { name = "aegis"; }
    ];
    initialScript = ''
      DO
      $do$
      BEGIN
        IF NOT EXISTS (
          SELECT FROM pg_catalog.pg_roles WHERE rolname = 'aegis'
        ) THEN
          CREATE ROLE aegis LOGIN PASSWORD 'aegis';
        END IF;
      END
      $do$;

      ALTER DATABASE aegis OWNER TO aegis;
      GRANT ALL PRIVILEGES ON DATABASE aegis TO aegis;
    '';
  };

  processes = {
    llm.exec = "scripts/with-log.sh .appdata/logs/llm.log scripts/run-llm-server.sh";
    netd.exec = "scripts/with-log.sh .appdata/logs/netd.log scripts/run-netd-dev.sh";
    orchestrator.exec = "scripts/with-log.sh .appdata/logs/orchestrator.log cargo watch --watch Cargo.toml --watch Cargo.lock --watch crates/orchestrator --watch crates/netd --ignore .stage-work --ignore .venv --ignore models --ignore stage --ignore target -x 'run -p aegis-orchestrator --bin aegis-orchestrator'";
    shim.exec = "scripts/with-log.sh .appdata/logs/shim.log cargo watch --watch Cargo.toml --watch Cargo.lock --watch crates/shim --ignore .stage-work --ignore .venv --ignore models --ignore stage --ignore target -x 'run -p aegis-shim'";
    web.exec = "scripts/with-log.sh .appdata/logs/web.log npm --prefix apps/web run dev -- --host 127.0.0.1";
  };

  scripts = {
    aegis-check.exec = ''
      cargo fmt --all --check
      cargo check --workspace
      npm --prefix apps/web run build
    '';

    aegis-build-static-shim.exec = ''
      scripts/build-static-shim.sh
    '';

    aegis-update-rootfs.exec = ''
      scripts/update-rootfs-shim.sh
    '';

    aegis-stage-network.exec = ''
      scripts/setup-stage-network.sh
    '';

    aegis-netd-install.exec = ''
      scripts/install-netd-helper.sh
    '';

    aegis-run-stage.exec = ''
      echo "Firecracker stages are now started by the Orchestrator through the Rust Firecracker API client."
      echo "Use: AEGIS_STAGE_PROVIDER=firecracker devenv up"
    '';

    aegis-start.exec = ''
      scripts/start-aegis.sh
    '';

    aegis-stop.exec = ''
      scripts/stop-aegis.sh
    '';

    aegis-llm-start.exec = ''
      scripts/start-llm.sh
    '';

    aegis-llm-stop.exec = ''
      scripts/stop-llm.sh
    '';

    aegis-dev.exec = ''
      scripts/start-aegis.sh
    '';

    aegis-db-migrate.exec = ''
      scripts/db-migrate.sh
    '';

    aegis-db-status.exec = ''
      scripts/db-status.sh
    '';

    aegis-db-new.exec = ''
      scripts/db-new-migration.sh "$@"
    '';

    aegis-db-reset.exec = ''
      scripts/db-reset.sh
    '';

    aegis-stage-check.exec = ''
      echo "KVM devices:"
      ls -l /dev/kvm || true
      echo
      echo "Firecracker:"
      firecracker --version || true
      echo
      echo "OpenVPN:"
      openvpn --version | head -n 1 || true
      echo
      echo "Stage kernel:"
      scripts/check-stage-kernel.sh || true
    '';

    aegis-kernel-check.exec = ''
      scripts/check-stage-kernel.sh "$@"
    '';

    aegis-kernel-build.exec = ''
      scripts/build-stage-kernel.sh "$@"
    '';

    aegis-llm-deps.exec = ''
      scripts/setup-llm-python.sh
    '';
  };

  enterShell = ''
    echo "Aegis dev shell"
    echo "DATABASE_URL=$DATABASE_URL"
    echo "Model path: $AEGIS_MODEL_PATH"
    echo "Run 'scripts/setup-llm-python.sh' once to install local DeepHat Python runtime deps."
    echo "Run 'aegis-start' to prepare the netd helper/rootfs and start the full stack."
    echo "After preparation, 'devenv up' starts Postgres, LLM, netd, Orchestrator, Shim, and Web."
    echo "Use Ctrl-C to stop the stack; run 'scripts/stop-aegis.sh' to force TAP cleanup."
    echo "Run 'aegis-db-migrate' or 'aegis-db-status' to manage database migrations."
    echo "Run 'aegis-stage-check' to verify host Firecracker prerequisites."
  '';
}
