#!/usr/bin/env bash
# Ephemeral OpenSSH, no host mounts, SSH keys or credentials from the runner.
set -euo pipefail
server=$(docker run --rm -d -p 127.0.0.1::22 debian:trixie-slim sleep infinity)
trap 'docker rm -f "$server" >/dev/null' EXIT

docker exec -i "$server" sh -se <<'SETUP'
apt-get update -qq
DEBIAN_FRONTEND=noninteractive apt-get install -qqy --no-install-recommends openssh-server >/dev/null
useradd -s /bin/sh alice
mkdir -p /run/sshd
install -d -o alice /home/alice /run/input
# Only a login shell with a PTY reaches this point. Record exactly what arrives
# on each terminal, including any bytes sent before the test starts typing.
cat >/etc/profile <<'PROFILE'
test -t 0 || exit 1
stty raw -echo || exit 1
printf 'READY\r\n'
exec tee "/run/input/$$"
PROFILE
/usr/sbin/sshd -f /dev/null -h /etc/ssh/ssh_host_ed25519_key -E /run/sshd.log \
  -o LogLevel=VERBOSE -o AllowUsers=alice -o PrintMotd=no
SETUP

password=$(openssl rand -hex 24)
printf 'alice:%s\n' "$password" | docker exec -i "$server" chpasswd
endpoint=$(docker port "$server" 22/tcp)
host_key=$(docker exec "$server" cut -d' ' -f1,2 /etc/ssh/ssh_host_ed25519_key.pub)
RUSTTERM_OPENSSH_PORT="${endpoint##*:}" RUSTTERM_OPENSSH_PASSWORD="$password" \
  RUSTTERM_OPENSSH_HOST_KEY="$host_key" cargo test --offline --locked --test openssh -- --ignored

docker exec -i "$server" bash -seu <<'VERIFY'
# No additional exec/subsystem sessions, not even transient probes.
grep 'Starting session:' /run/sshd.log
test "$(grep -c 'Starting session:' /run/sshd.log)" = 3
test "$(grep -c 'Starting session: shell on ' /run/sshd.log)" = 3
test -z "$(find /home/alice /tmp -mindepth 1 -print -quit)"
cd /run/input
mapfile -t sessions < <(ls | sort -n)
test "${#sessions[@]}" = 3
cmp "${sessions[0]}" <(printf 'alpha\rdone')
cmp "${sessions[1]}" <(printf 'beta-live')
cmp "${sessions[2]}" <(printf 'gamma')
VERIFY
