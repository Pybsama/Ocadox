#!/bin/sh
# Run your Lobe models on a GPU server you rent (a GPU VPS, or a pod on a GPU
# rental site) or own. Lobe and your code stay on your PC; this server only
# runs the models, reached privately over your own Tailscale network.
#
# It sets up:
#   1. the NVIDIA driver, if the server doesn't have one (a VPS; a rented pod
#      already has its host's driver)
#   2. Tailscale
#   3. Ollama, or for a Tesla K80 ollama37 (github.com/dogkeeper886/ollama37),
#      a fork of Ollama that still supports it (current Ollama doesn't)
#   4. `lobe node`, so your Lobe sees this GPU and its models
#   5. models that fit its GPU
#
# Ollama has no password and a rented server is on the internet, so nothing
# here listens on the server's public address: only on Tailscale.
#
# Run as root:   curl -fsSL https://raw.githubusercontent.com/kennethyork/Lobe/main/scripts/gpu-node.sh | sh
# On a VPS that needs a driver it stops once for a reboot; run it again after.
#
# Options (environment):
#   TS_AUTHKEY=tskey-...   sign in to Tailscale without a browser (needed in a pod)
#   MODELS="a b"           models to pull (default: picked for the GPU; "" pulls none)
#   NODE_PORT=7880         the node's port
set -eu

say() { printf '\n\033[1m%s\033[0m\n' "$*"; }
fail() { printf '\n\033[31m%s\033[0m\n' "$*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || fail "Run this as root (sudo sh, or the root shell of your rented server)."
NODE_PORT="${NODE_PORT:-7880}"
export DEBIAN_FRONTEND=noninteractive
. /etc/os-release 2>/dev/null || true

# A full server (VPS) runs systemd; a rented pod is a container without it.
if [ -d /run/systemd/system ]; then KIND=server; else KIND=pod; fi
echo "This looks like a $KIND."

need() { command -v "$1" >/dev/null 2>&1; }
apt_install() { need apt-get || fail "This script needs Debian or Ubuntu (apt). Install $* yourself, then run it again."; apt-get update -q >/dev/null; apt-get install -y -q "$@"; }
need curl || apt_install curl ca-certificates

# 1. The driver ------------------------------------------------------------
IS_K80=no
if lspci 2>/dev/null | grep -qi "K80\|GK210"; then IS_K80=yes; fi
if ! nvidia-smi -L >/dev/null 2>&1; then
  [ "$KIND" = server ] || fail "nvidia-smi doesn't work in this pod. Rented pods get the driver from their host: pick a GPU pod (with an NVIDIA image) and try again."
  need lspci || apt_install pciutils
  lspci | grep -qi nvidia || fail "No NVIDIA GPU shows up on this server (lspci). Check with your host that a GPU is attached."
  if lspci | grep -qi "K80\|GK210"; then IS_K80=yes; fi
  if [ "${ID:-}" = debian ]; then
    if ! grep -rqs "non-free" /etc/apt/sources.list /etc/apt/sources.list.d/; then
      echo "deb http://deb.debian.org/debian ${VERSION_CODENAME:-bookworm} main contrib non-free non-free-firmware" > /etc/apt/sources.list.d/lobe-nonfree.list
    fi
    if [ "$IS_K80" = yes ]; then
      say "Installing the NVIDIA 470 Tesla driver (the K80's last driver)"
      apt_install "linux-headers-$(uname -r)" nvidia-tesla-470-driver nvidia-tesla-470-smi
    else
      say "Installing the NVIDIA driver"
      apt_install "linux-headers-$(uname -r)" nvidia-driver
    fi
  elif [ "${ID:-}" = ubuntu ]; then
    say "Installing the NVIDIA driver"
    apt_install ubuntu-drivers-common
    if [ "$IS_K80" = yes ]; then apt_install nvidia-driver-470-server; else ubuntu-drivers install; fi
  else
    fail "Install the NVIDIA driver for ${PRETTY_NAME:-this system} yourself (470 for a K80), reboot, and run this again."
  fi
  say "The driver is in. Reboot now (reboot), then run this script again to finish."
  exit 0
fi
nvidia-smi -L | grep -qi "K80" && IS_K80=yes
GPUS="$(nvidia-smi -L | sed 's/ (UUID.*//' | tr '\n' ';')"
VRAM_MB="$(nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits | awk '{s+=$1} END {print int(s)}')"
echo "GPU: $GPUS ($((VRAM_MB / 1024)) GB in all)"

# 2. Tailscale -------------------------------------------------------------
if ! need tailscale; then
  say "Installing Tailscale"
  curl -fsSL https://tailscale.com/install.sh | sh
fi
if [ "$KIND" = pod ] && ! tailscale status >/dev/null 2>&1; then
  # No systemd and usually no TUN device in a pod: Tailscale's userspace mode.
  mkdir -p /var/lib/tailscale
  nohup tailscaled --tun=userspace-networking --state=/var/lib/tailscale/tailscaled.state >/var/log/tailscaled.log 2>&1 &
  sleep 3
fi
if ! tailscale ip -4 >/dev/null 2>&1; then
  say "Signing this server in to your Tailscale"
  if [ -n "${TS_AUTHKEY:-}" ]; then
    tailscale up --authkey="$TS_AUTHKEY" --hostname="lobe-gpu"
  else
    [ "$KIND" = server ] || echo "Tip: in a pod, set TS_AUTHKEY (Tailscale admin > Keys) so this doesn't need a browser."
    tailscale up --hostname="lobe-gpu"
  fi
fi
TS="$(tailscale ip -4 | head -1)"
[ -n "$TS" ] || fail "This server has no Tailscale address yet. Run 'tailscale up', then this script again."
echo "Tailscale address: $TS"

# Where things listen: the Tailscale address on a server; in a pod (userspace
# Tailscale) 127.0.0.1, which Tailscale forwards its connections to.
if [ "$KIND" = server ]; then LISTEN="$TS"; else LISTEN=127.0.0.1; fi

# A systemd drop-in that starts a service after Tailscale has its address
# (so it can listen on it). $1: the file, $2: more [Service] lines.
after_tailscale() {
  mkdir -p "$(dirname "$1")"
  cat > "$1" <<EOF
[Unit]
After=tailscaled.service
Wants=tailscaled.service
[Service]
ExecStartPre=/bin/sh -c 'for i in \$(seq 1 60); do tailscale ip -4 >/dev/null 2>&1 && exit 0; sleep 1; done; exit 0'
$2
EOF
}

# 3. Ollama (ollama37 for a K80) --------------------------------------------
if [ "$IS_K80" = yes ]; then
  [ "$KIND" = server ] || fail "A K80 needs ollama37 in Docker, which a pod can't run. Use a VPS for a K80."
  if ! need docker; then say "Installing Docker"; apt_install docker.io; fi
  if ! need nvidia-ctk; then
    say "Installing NVIDIA's container toolkit"
    apt_install gnupg
    curl -fsSL https://nvidia.github.io/libnvidia-container/gpgkey | gpg --dearmor --yes -o /usr/share/keyrings/nvidia-container-toolkit-keyring.gpg
    curl -fsSL https://nvidia.github.io/libnvidia-container/stable/deb/nvidia-container-toolkit.list \
      | sed 's#deb https://#deb [signed-by=/usr/share/keyrings/nvidia-container-toolkit-keyring.gpg] https://#g' \
      > /etc/apt/sources.list.d/nvidia-container-toolkit.list
    apt_install nvidia-container-toolkit
    nvidia-ctk runtime configure --runtime=docker
  fi
  # Docker starts after Tailscale has its address, so the port can bind to it.
  after_tailscale /etc/systemd/system/docker.service.d/lobe-after-tailscale.conf ""
  systemctl daemon-reload
  systemctl restart docker
  say "Starting ollama37 (Ollama for the K80) on $LISTEN:11434 only"
  docker pull dogkeeper886/ollama37:latest
  docker rm -f ollama37 >/dev/null 2>&1 || true
  docker run -d --name ollama37 --restart unless-stopped \
    --runtime=nvidia --gpus all \
    -e OLLAMA_HOST=0.0.0.0:11434 -e NVIDIA_VISIBLE_DEVICES=all \
    -v ollama-data:/root/.ollama \
    -p "$LISTEN:11434:11434" \
    dogkeeper886/ollama37:latest
  PULL="docker exec ollama37 ollama pull"
else
  if ! need ollama; then
    say "Installing Ollama"
    need zstd || apt_install zstd
    curl -fsSL https://ollama.com/install.sh | sh
  fi
  if [ "$KIND" = server ]; then
    after_tailscale /etc/systemd/system/ollama.service.d/lobe.conf "Environment=OLLAMA_HOST=$LISTEN:11434"
    systemctl daemon-reload
    systemctl enable ollama >/dev/null 2>&1 || true
    systemctl restart ollama
  else
    pkill -f "ollama serve" 2>/dev/null || true
    OLLAMA_HOST="$LISTEN:11434" nohup ollama serve >/var/log/ollama.log 2>&1 &
  fi
  PULL="env OLLAMA_HOST=$LISTEN:11434 ollama pull"
fi
for i in $(seq 1 30); do curl -fs "http://$LISTEN:11434/api/tags" >/dev/null && break; sleep 2; done
curl -fs "http://$LISTEN:11434/api/tags" >/dev/null || fail "Ollama didn't start on $LISTEN:11434. Check: docker logs ollama37, journalctl -u ollama, or /var/log/ollama.log"

# 4. Models that fit -----------------------------------------------------------
if [ -z "${MODELS+set}" ]; then
  # The names Lobe knows, so they turn up as lobes when you add this machine.
  if [ "$IS_K80" = yes ]; then MODELS="qwen3:14b qwen3.5:9b"
  elif [ "$VRAM_MB" -ge 40000 ]; then MODELS="qwen3.6:27b-coding gpt-oss:20b gemma4:26b qwen3.5:9b"
  elif [ "$VRAM_MB" -ge 22000 ]; then MODELS="qwen3.6:27b-coding gpt-oss:20b qwen3.5:9b"
  elif [ "$VRAM_MB" -ge 14000 ]; then MODELS="qwen3:14b gpt-oss:20b qwen3.5:9b"
  else MODELS="qwen3.5:9b qwen3:8b"
  fi
fi
for m in $MODELS; do
  say "Pulling $m (this can take a while)"
  $PULL "$m" || echo "Couldn't pull $m; carrying on."
done

# 5. Lobe's node ------------------------------------------------------------
if ! need lobe && [ ! -x /usr/local/bin/lobe ]; then
  say "Installing the lobe command"
  curl -fsSL https://raw.githubusercontent.com/kennethyork/Lobe/main/install.sh | LOBE_DIR=/usr/local/bin sh
fi
LOBE="$(command -v lobe || echo /usr/local/bin/lobe)"
NODE_ARGS="node --port=$NODE_PORT --bind=$LISTEN --ollama=http://$LISTEN:11434"
if [ "$KIND" = server ]; then
  cat > /etc/systemd/system/lobe-node.service <<EOF
[Unit]
Description=Lobe node (runs your Lobe models on this GPU, over Tailscale)
After=network-online.target tailscaled.service docker.service ollama.service
Wants=network-online.target tailscaled.service

[Service]
Environment=HOME=/root
ExecStartPre=/bin/sh -c 'for i in \$(seq 1 60); do tailscale ip -4 >/dev/null 2>&1 && exit 0; sleep 1; done; exit 1'
ExecStart=$LOBE $NODE_ARGS
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable lobe-node >/dev/null
  systemctl restart lobe-node
else
  pkill -f "lobe node" 2>/dev/null || true
  HOME=/root nohup "$LOBE" $NODE_ARGS >/var/log/lobe-node.log 2>&1 &
fi
for i in $(seq 1 20); do [ -s /root/.lobe-node-token ] && break; sleep 1; done
TOKEN="$(cat /root/.lobe-node-token 2>/dev/null || echo "see the node's log")"

say "Done. This GPU is ready to run your Lobe models."
cat <<EOF

On your PC (signed in to the same Tailscale), add it:

  lobe machines add http://$TS:$NODE_PORT $TOKEN

or in the app: Limits > Machines > Add a machine, with
  Address: http://$TS:$NODE_PORT
  Token:   $TOKEN

Then choose where models run: Limits > Machines > Models run on, or
  lobe machines local off     (only on your other machines; the 3090 stays free)

More models:  $PULL <model>
EOF
if [ "$KIND" = pod ]; then
  cat <<EOF

This is a pod: Ollama, Tailscale and the node run until it stops. When it
restarts, run this script again (or put it in the pod's start command, with
TS_AUTHKEY set). Pulled models stay if /root/.ollama is on its volume.
EOF
fi
