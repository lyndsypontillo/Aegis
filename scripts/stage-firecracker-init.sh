#!/bin/sh
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

INIT_LOG=/var/log/aegis-init.log

log() {
  now="$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo boot)"
  printf '%s [aegis-init] %s\n' "${now}" "$*" | tee -a "${INIT_LOG}" 2>/dev/null || true
}

run_step() {
  step="$1"
  shift
  log "start: ${step}"
  if "$@" >>"${INIT_LOG}" 2>&1; then
    log "ok: ${step}"
  else
    code="$?"
    log "warn: ${step} failed with exit ${code}"
    return "${code}"
  fi
}

mkdir -p /proc /sys /run /tmp /dev /dev/pts /dev/net /var/log
touch "${INIT_LOG}" 2>/dev/null || true
log "stage init started"

run_step "mount devtmpfs" mount -t devtmpfs devtmpfs /dev 2>/dev/null || true
mkdir -p /dev/pts /dev/net
run_step "mount proc" mount -t proc proc /proc 2>/dev/null || true
log "kernel cmdline: $(cat /proc/cmdline 2>/dev/null || echo unavailable)"
run_step "mount sysfs" mount -t sysfs sysfs /sys 2>/dev/null || true
run_step "mount devpts" mount -t devpts devpts /dev/pts 2>/dev/null || true
run_step "mount tmpfs /run" mount -t tmpfs tmpfs /run 2>/dev/null || true

# OpenVPN needs /dev/net/tun. This only works if the guest kernel has TUN support.
if [ ! -c /dev/net/tun ]; then
  log "creating /dev/net/tun"
  run_step "mknod /dev/net/tun" mknod /dev/net/tun c 10 200 2>/dev/null || true
  run_step "chmod /dev/net/tun" chmod 0666 /dev/net/tun 2>/dev/null || true
else
  log "/dev/net/tun already exists"
fi
if grep -q '^ *200 tun$' /proc/misc 2>/dev/null; then
  log "kernel reports TUN misc device support"
else
  log "warn: kernel does not list TUN support in /proc/misc"
fi
if command -v ip >/dev/null 2>&1; then
  ip link delete agtun0 >/dev/null 2>&1 || true
  if ip tuntap add dev agtun0 mode tun >>"${INIT_LOG}" 2>&1; then
    log "ok: guest TUN creation check"
    ip link delete agtun0 >/dev/null 2>&1 || true
  else
    log "warn: guest TUN creation check failed"
  fi
fi

run_step "remount root rw" mount -o remount,rw / 2>/dev/null || true

run_step "set hostname" hostname kali-aegis 2>/dev/null || true

log "booted rootfs; kernel configured eth0 via ip= boot args"
ip addr show eth0 >/var/log/aegis-eth0.log 2>&1 || true
ip route show >>/var/log/aegis-eth0.log 2>&1 || true
cat /var/log/aegis-eth0.log >>"${INIT_LOG}" 2>/dev/null || true

mkdir -p /run/sshd
if [ -x /usr/sbin/sshd ]; then
  run_step "start sshd" /usr/sbin/sshd 2>/var/log/sshd-start.log || true
else
  log "sshd is not installed"
fi

echo "OpenVPN is managed by aegis-shim; not autostarting a baked profile." > /var/log/openvpn-aegis.log

if [ -x /usr/local/bin/aegis-shim ]; then
  log "found aegis-shim: $(ls -l /usr/local/bin/aegis-shim 2>/dev/null || echo unavailable)"

  if [ -f /etc/aegis/shim.env ]; then
    log "loading /etc/aegis/shim.env"
    . /etc/aegis/shim.env
  else
    log "no /etc/aegis/shim.env found"
  fi

  log "shim bind: ${AEGIS_SHIM_HOST:-unset}:${AEGIS_SHIM_PORT:-unset}; shell=${AEGIS_ENABLE_SHELL:-unset}; openvpn=${AEGIS_ENABLE_OPENVPN:-unset}"
  log "starting aegis-shim"
  nohup /usr/local/bin/aegis-shim ${AEGIS_SHIM_ARGS:-} \
    >/var/log/aegis-shim.log \
    2>&1 &
  shim_pid="$!"
  log "aegis-shim launched with pid ${shim_pid}"

  sleep 1
  if kill -0 "${shim_pid}" 2>/dev/null; then
    log "aegis-shim is still running after launch"
  else
    log "aegis-shim exited during startup; recent shim log follows"
    tail -40 /var/log/aegis-shim.log >>"${INIT_LOG}" 2>/dev/null || true
  fi
else
  log "missing /usr/local/bin/aegis-shim"
  echo "Missing /usr/local/bin/aegis-shim" > /var/log/aegis-shim.log
fi

log "process snapshot:"
ps aux >>"${INIT_LOG}" 2>/dev/null || true
log "stage init completed; handing serial console to root shell"

echo
echo "Kali Aegis Firecracker shell on ttyS0"
echo "Serial console has a root shell."
echo
echo "Useful checks:"
echo "  cat /var/log/aegis-shim.log"
echo "  cat /var/log/openvpn-aegis.log"
echo "  cat /var/log/aegis-eth0.log"
echo "  ps aux | grep -E 'aegis-shim|openvpn'"
echo

exec setsid sh -c 'exec /bin/bash -l < /dev/ttyS0 > /dev/ttyS0 2>&1'
