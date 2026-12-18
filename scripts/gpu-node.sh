#!/bin/sh
# Run your Ocadox models on a GPU server you rent (a GPU VPS, or a pod on a GPU
# rental site) or own. Ocadox and your code stay on your PC; this server only
# runs the models, reached privately over your own Tailscale network.
#
# It sets up:
#   1. the NVIDIA driver, if the server doesn't have one (a VPS; a rented pod
#      already has its host's driver)
#   2. Tailscale
#   3. Ollama, or for a Tesla K80 ollama37 (github.com/dogkeeper886/ollama37),
#      a fork of Ollama that still supports it (current Ollama doesn't)
#   4. `ocadox node`, so your Ocadox sees this GPU and its models
#   5. models that fit its GPU
#
# Ollama has no password and a rented server is on the internet, so nothing
# here listens on the server's public address: only on Tailscale.
#
# Run as root:   curl -fsSL https://raw.githubusercontent.com/kennethyork/Ocadox/main/scripts/gpu-node.sh | sh
# On a VPS that needs a driver it stops once for a reboot; run it again after.
#
# Options (environment):
#   TS_AUTHKEY=tskey-...   sign in to Tailscale without a browser (needed in a pod)
#   K80_POWER_W=110      a K80's power cap per GPU, set at every boot (its most is 149)
#   MODELS="a b|c"         models to pull ("b|c": b, or c if b won't run here; default: a lineup for the GPU; "" pulls none)
#   NODE_PORT=7880         the node's port
#   SERVERS="ollama"       model servers to run: ollama (ollama37 on a K80),
#                          llamacpp (llama.cpp; built for the K80 there, with
#                          llama-swap switching between its models), vllm
#                          (newer GPUs only). Several: SERVERS="ollama llamacpp"
#   LLAMACPP_MODELS="owner/repo/file.gguf ..."   GGUF files from Hugging Face
#                          for llama.cpp (default: one that fits the GPU)
#   VLLM_MODEL=Qwen/Qwen3-14B-AWQ   the model vLLM serves
#
# Ocadox itself on the server, all the time (SERVER=1): so it keeps working
# with your PC off. Your projects live on the server then (sync through git);
# use it from the Ocadox phone app, a browser, or your PC, over Tailscale.
#   SERVER=1               also run Ocadox here (a VPS, not a pod)
#   REPO=https://github.com/you/project   clone this as the project (else an empty one)
#   PACK=/root/my-brain.ocadoxpack   what your PC's brain learned (ocadox pack export
#                          my-brain --no-adapters on the PC, then copy it here)
#   OCADOX_PORT=7879         Ocadox's port
#   IMAGES=0               on a K80, skip building the K80 version of the image maker
#   DATA_DIR=/mnt/data     keep models, Docker's storage and builds on this disk
#                          (a bigger one mounted there) instead of the main disk;
#                          what's already downloaded is moved there, and later
#                          setups keep using it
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
      echo "deb http://deb.debian.org/debian ${VERSION_CODENAME:-bookworm} main contrib non-free non-free-firmware" > /etc/apt/sources.list.d/ocadox-nonfree.list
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
  echo "OCADOX-REBOOT"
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
    tailscale up --authkey="$TS_AUTHKEY" --hostname="ocadox-gpu"
  else
    [ "$KIND" = server ] || echo "Tip: in a pod, set TS_AUTHKEY (Tailscale admin > Keys) so this doesn't need a browser."
    tailscale up --hostname="ocadox-gpu"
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

# Docker with NVIDIA's container toolkit (ollama37, llama.cpp, vLLM run in it).
DOCKER_READY=no
docker_gpu() {
  [ "$DOCKER_READY" = yes ] && return 0
  [ "$KIND" = server ] || fail "This needs Docker, which a pod can't run. Use a VPS, or SERVERS=ollama."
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
  # Docker starts after Tailscale has its address, so ports can bind to it.
  after_tailscale /etc/systemd/system/docker.service.d/ocadox-after-tailscale.conf ""
  systemctl daemon-reload
  systemctl restart docker
  docker_on_data_dir
  DOCKER_READY=yes
}

# DATA_DIR: keep big things on another disk ------------------------------------
# Check it's a folder on a different disk from the system, before anything is
# put there.
# Remembered, so running the setup again without it keeps using that disk.
[ -n "${DATA_DIR:-}" ] || DATA_DIR=$(cat /etc/ocadox/data-dir 2>/dev/null || true)
if [ -n "${DATA_DIR:-}" ]; then
  DATA_DIR="${DATA_DIR%/}"
  [ -d "$DATA_DIR" ] || fail "There's no folder $DATA_DIR. Mount the disk there first (see lsblk), then run the setup again."
  if [ "$(df -P "$DATA_DIR" | awk 'NR==2 {print $1}')" = "$(df -P / | awk 'NR==2 {print $1}')" ]; then
    fail "$DATA_DIR is on the same disk as the system. Mount the bigger disk there first (mount /dev/... $DATA_DIR, and add it to /etc/fstab), then run the setup again."
  fi
  mkdir -p /etc/ocadox && echo "$DATA_DIR" > /etc/ocadox/data-dir
  say "Keeping models and builds on $DATA_DIR ($(df -Ph "$DATA_DIR" | awk 'NR==2 {print $4}') free)"
fi
BIG="${DATA_DIR:-/var/lib}"

# Move Docker's storage to DATA_DIR, once, keeping every container, volume and
# image: /var/lib/docker (volumes: ollama37's models, vLLM's cache) and
# /var/lib/containerd (images, when Docker keeps them there). Each is copied to
# DATA_DIR and mounted back where it was, so neither Docker nor containerd
# needs a setting changed, whichever way this Docker stores things.
docker_on_data_dir() {
  [ -n "${DATA_DIR:-}" ] || return 0
  todo=""
  for d in /var/lib/docker /var/lib/containerd; do
    [ -d "$d" ] || continue
    [ "$(df -P "$d" | awk 'NR==2 {print $1}')" = "$(df -P "$DATA_DIR" | awk 'NR==2 {print $1}')" ] && continue
    todo="$todo $d"
  done
  [ -n "$todo" ] || return 0
  used=$(du -skx $todo 2>/dev/null | awk '{s+=$1} END {print s+0}')
  free=$(df -Pk "$DATA_DIR" | awk 'NR==2 {print $4}')
  [ "${used:-0}" -lt "${free:-0}" ] || fail "Docker's storage ($((used / 1048576)) GB) doesn't fit on $DATA_DIR."
  say "Moving Docker's storage (models and images included, $((used / 1048576)) GB) to $DATA_DIR"
  # Stop the containers, then Docker and containerd, then unmount whatever
  # is still mounted inside (a running container's image layers), so the
  # copy is complete and the old folders can really be emptied.
  docker ps -q 2>/dev/null | xargs -r docker stop -t 30 >/dev/null 2>&1 || true
  systemctl stop docker docker.socket containerd 2>/dev/null || true
  for d in $todo; do
    findmnt -rn -o TARGET 2>/dev/null | grep "^$d/" | sort -r | while read -r m; do umount -l "$m" 2>/dev/null || true; done
  done
  for d in $todo; do
    to="$DATA_DIR/$(basename "$d")"
    mkdir -p "$to"
    if ! cp -a "$d/." "$to/"; then
      systemctl start containerd docker 2>/dev/null || true
      fail "Couldn't copy $d to $to. Nothing was changed; Docker is running as before."
    fi
  done
  for d in $todo; do
    to="$DATA_DIR/$(basename "$d")"
    # The copy is in place: free the system disk, then mount the copy here,
    # now and at every boot (after the disk itself).
    find "$d" -mindepth 1 -maxdepth 1 -exec rm -rf {} + 2>/dev/null || true
    left=$(du -sk "$d" 2>/dev/null | awk '{print int($1/1048576)}')
    [ "${left:-0}" -eq 0 ] || echo "$left GB of the old $d couldn't be removed; after the setup: mount --bind / /mnt && rm -rf /mnt$d/* && umount /mnt"
    mount --bind "$to" "$d"
    grep -q " $d none bind" /etc/fstab || echo "$to $d none bind,x-systemd.requires-mounts-for=$DATA_DIR 0 0" >> /etc/fstab
  done
  # Docker and containerd wait for those mounts at boot, so they never start
  # with empty storage.
  for unit in docker containerd; do
    mkdir -p "/etc/systemd/system/$unit.service.d"
    printf '[Unit]\nRequiresMountsFor=%s\n' "$todo" > "/etc/systemd/system/$unit.service.d/ocadox-data-dir.conf"
  done
  systemctl daemon-reload
  systemctl start containerd 2>/dev/null || true
  systemctl start docker || fail "Docker didn't start after the move. Its storage is in $DATA_DIR, mounted at$todo."
  echo "Docker's storage is on $DATA_DIR now; $(df -Ph / | awk 'NR==2 {print $4}') free on the system disk."
}

# Move a folder of downloads to DATA_DIR, once.
move_to_data() {
  from="$1"; to="$2"
  [ "$from" = "$to" ] && return 0
  if [ -d "$from" ] && [ -n "$(ls -A "$from" 2>/dev/null)" ]; then
    say "Moving $from to $to"
    mkdir -p "$to"
    cp -a "$from/." "$to/" && rm -rf "$from"
  fi
}

# The llama.cpp commit ollama37 builds for the K80. Newer llama.cpp stops
# compiling with CUDA 11.4 (the last CUDA for a K80) now and then, so build the
# commit ollama37 is known to work with; 7049736b if its repo can't be read.
LLAMACPP_K80_FALLBACK=7049736b2dd9011bf819e298b844ebbc4b5afdc9
llamacpp_k80_commit() {
  c=$(curl -fsSL --max-time 20 https://raw.githubusercontent.com/dogkeeper886/ollama37/main/Makefile.sync 2>/dev/null | sed -n 's/^FETCH_HEAD=\([0-9a-f]\{40\}\)$/\1/p' | head -1)
  echo "${c:-$LLAMACPP_K80_FALLBACK}"
}

# Compile jobs at once: one per core, but no more than one per 2 GB of free
# memory, so a small server doesn't run out of memory partway through.
build_jobs() {
  cores=$(nproc)
  mem=$(awk '/MemAvailable/ {print int($2/2097152)}' /proc/meminfo 2>/dev/null || echo "$cores")
  [ "${mem:-0}" -ge 1 ] || mem=1
  [ "$mem" -lt "$cores" ] && echo "$mem" || echo "$cores"
}

# A K80 build of a ggml program (llama.cpp, stable-diffusion.cpp, kokoro.cpp):
# CUDA 11.4, architecture 37, in ollama37's build image, with its CUDA
# libraries beside it and a wrapper that finds them. $1: repo URL, $2: program,
# $3: folder, $4: packages the build needs (yum/dnf names; apt names after a /),
# $5: the commit to build (the newest if not given).
build_k80() {
  repo="$1"; prog="$2"; out="$3"; pkgs="${4:-}"; ref="${5:-}"
  [ -x "$out/$prog-k80" ] && return 0
  docker_gpu
  say "Building $prog for the K80 (this takes a while)"
  mkdir -p "$out"
  # The source and build folders stay on this server until the build works,
  # so running the setup again only rebuilds what's left, not everything.
  work="${DATA_DIR:-/var/cache}/ocadox-k80/$prog"
  mkdir -p "$work"
  docker run --rm -v "$out:/out" -v "$work:/work" -e REPO="$repo" -e PROG="$prog" -e PKGS="$pkgs" -e REF="$ref" -e JOBS="$(build_jobs)" dogkeeper886/ollama37-builder:latest bash -lc '
    set -e
    command -v git >/dev/null || { (dnf -y install git || yum -y install git || (apt-get update && apt-get install -y git)) >/dev/null; }
    if [ -n "$PKGS" ]; then
      rpm=${PKGS%%/*}; deb=${PKGS#*/}
      { (dnf -y install epel-release || yum -y install epel-release || true) && (dnf -y install $rpm || yum -y install $rpm); } >/dev/null 2>&1 || { apt-get update && apt-get install -y $deb; } >/dev/null
    fi
    # Get the commit (or the newest), updating the kept source in place: files
    # that did not change keep their times, so they are not compiled again.
    git config --global --add safe.directory "*"
    [ -d /work/src/.git ] || { rm -rf /work/src; git init -q /work/src; git -C /work/src remote add origin "$REPO"; }
    git -C /work/src fetch -q --depth 1 origin "${REF:-HEAD}"
    [ "$(git -C /work/src rev-parse HEAD 2>/dev/null)" = "$(git -C /work/src rev-parse FETCH_HEAD)" ] || git -C /work/src checkout -q -f FETCH_HEAD
    git -C /work/src submodule update -q --init --recursive --depth 1
    # The image puts GCC 10 in /usr/local, but its c++ is still the system
    # GCC 8, which links without std::filesystem. Build with GCC 10, as
    # ollama37 does.
    if [ -x /usr/local/bin/g++ ]; then export CC=/usr/local/bin/gcc CXX=/usr/local/bin/g++; fi
    cmake -S /work/src -B /work/b -DCMAKE_BUILD_TYPE=Release -DGGML_CUDA=ON -DSD_CUDA=ON -DKOKORO_CUDA=ON -DKOKORO_VULKAN=OFF -DCMAKE_CUDA_ARCHITECTURES=37 -DGGML_NATIVE=OFF -DLLAMA_CURL=OFF -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF >/dev/null
    # Only the program (llama.cpp has dozens), and without the harmless CUDA 11.4
    # warnings that would bury a real error.
    tgt=""; [ "$PROG" = llama-server ] && tgt="--target llama-server"
    set -o pipefail
    cmake --build /work/b -j"$JOBS" $tgt 2>&1 | { grep -v -e "missing return statement" -e "Wno-deprecated-gpu-targets" || true; } \
      || { echo "The build failed: the lines above with error: say why."; exit 1; }
    set +o pipefail
    bin=""
    for c in /work/b/bin/$PROG /work/b/bin/${PROG%-cli} /work/b/$PROG; do [ -x "$c" ] && { bin=$c; break; }; done
    [ -n "$bin" ] || { echo "The build finished, but $PROG is not in /work/b/bin."; ls /work/b/bin 2>/dev/null; exit 1; }
    cp "$bin" /out/$PROG
    for lib in $(ldd /out/$PROG | awk "/cublas|cudart|libggml|libllama|libmtmd/ {print \$3}"); do
      cp -L "$lib" /out/ || { echo "Could not copy $lib beside $PROG."; exit 1; }
    done
  ' || { echo "Couldn't build $prog for the K80. Run the setup again to carry on from where it stopped."; return 1; }
  printf '#!/bin/sh\nLD_LIBRARY_PATH=%s${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH} exec %s/%s "$@"\n' "$out" "$out" "$prog" > "$out/$prog-k80"
  chmod +x "$out/$prog-k80"
  # Built: the source and build folders are not needed any more.
  rm -rf "$work"
}

SERVERS="${SERVERS:-ollama}"
has_server() { case " $SERVERS " in *" $1 "*) return 0;; esac; return 1; }

# 3. Ollama (ollama37 for a K80) --------------------------------------------
if has_server ollama; then
if [ "$IS_K80" = yes ]; then
  [ "$KIND" = server ] || fail "A K80 needs ollama37 in Docker, which a pod can't run. Use a VPS for a K80."
  docker_gpu
  # ollama37 sees no GPU without the CUDA unified-memory device files, which
  # the 470 driver doesn't always make at boot: make them now and at every boot.
  # And keep the card steady: persistence mode keeps the driver attached, and
  # a power cap (K80_POWER_W per GPU, 110 W of its 149 W by default) keeps it
  # cooler and easier on the server's power. A K80 that overheats or draws
  # too much drops off the bus (NVIDIA error 79) until the server restarts.
  K80_POWER_W="${K80_POWER_W:-110}"
  need nvidia-modprobe || apt_install nvidia-modprobe || true
  cat > /etc/systemd/system/ocadox-nvidia-uvm.service <<UNIT
[Unit]
Description=K80 ready for ollama37: CUDA device files, persistence mode, power cap (Ocadox)
Before=docker.service
[Service]
Type=oneshot
ExecStart=/bin/sh -c 'nvidia-modprobe -u -c=0 || true'
ExecStart=/bin/sh -c 'nvidia-smi -pm 1 || true'
ExecStart=/bin/sh -c 'nvidia-smi -pl $K80_POWER_W || true'
[Install]
WantedBy=multi-user.target
UNIT
  systemctl daemon-reload
  systemctl enable ocadox-nvidia-uvm >/dev/null 2>&1 || true
  systemctl start ocadox-nvidia-uvm >/dev/null 2>&1 || true
  echo "K80: persistence mode on, power capped at $K80_POWER_W W per GPU (K80_POWER_W changes it)."
  if ! nvidia-smi -L >/dev/null 2>&1; then
    fail "The K80 isn't answering: $(nvidia-smi 2>&1 | head -1). If the kernel log says it fell off the bus (sudo dmesg | grep -i xid), restart the server and run the setup again; if it keeps happening, ask your provider about the card's cooling and power."
  fi
  say "Starting ollama37 (Ollama for the K80, the newest build) on $LISTEN:11434 only"
  docker pull dogkeeper886/ollama37:latest
  start_ollama37() {
    docker rm -f ollama37 >/dev/null 2>&1 || true
    docker run -d --name ollama37 --restart unless-stopped \
      --runtime=nvidia --gpus all \
      -e OLLAMA_HOST=0.0.0.0:11434 -e NVIDIA_VISIBLE_DEVICES=all \
      -v ollama-data:/root/.ollama \
      -p "$LISTEN:11434:11434" \
      dogkeeper886/ollama37:latest >/dev/null
  }
  # Ollama logs "inference compute ... library=CUDA" for each GPU it can use
  # (older builds wrote "cuda"; with no GPU it logs "library=cpu"). Finding
  # both of a K80's GPUs can take a while, so wait up to a minute.
  sees_gpus() {
    for i in $(seq 1 60); do
      n=$(docker logs ollama37 2>&1 | grep -ic 'inference compute.*library=cuda' || true)
      [ "${n:-0}" -gt 0 ] && { echo "ollama37 sees $n GPU(s)."; return 0; }
      sleep 1
    done
    return 1
  }
  start_ollama37
  if ! sees_gpus; then
    echo "ollama37 doesn't see the K80 yet; making the CUDA device files and trying again."
    nvidia-modprobe -u -c=0 2>/dev/null || true
    start_ollama37
    sees_gpus || fail "ollama37 started but can't use the K80, so models would run on the CPU. Check nvidia-smi works, then: docker logs ollama37"
  fi
  PULL="docker exec ollama37 ollama pull"
else
  if ! need ollama; then
    say "Installing Ollama"
    need zstd || apt_install zstd
    curl -fsSL https://ollama.com/install.sh | sh
  fi
  if [ "$KIND" = server ]; then
    after_tailscale /etc/systemd/system/ollama.service.d/ocadox.conf "Environment=OLLAMA_HOST=$LISTEN:11434"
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
fi

# 4. Models that fit -----------------------------------------------------------
# A lineup that covers every kind of step the brain routes (code, reasoning,
# planning, quick answers, pictures), so it has a lobe for each. These are
# names Ocadox knows, so each turns up with its scores when you add this
# machine. "a|b" means a, or b if a can't be pulled or won't run here (ollama37
# is an older Ollama and may not run the newest models).
if [ -z "${MODELS+set}" ]; then
  if [ "$IS_K80" = yes ]; then
    # All 24 GB: the big ones are split across the K80's two 12 GB GPUs, and
    # are mixture-of-experts models where they can be (only a few billion
    # weights work per word, which is what keeps a K80 quick enough). The
    # smaller ones fit one GPU, so two run at once. The most useful come
    # first, in case the disk fills up.
    MODELS="qwen3-coder:30b|glm-4.7-flash|qwen3:14b|gpt-oss:20b gpt-oss:20b|magistral:24b|deepseek-r1:14b qwen3:14b|qwen3.5:9b qwen3.5:9b|qwen3:8b granite4.2:3b|lfm3:1.7b qwen3-vl:8b|gemma4:e4b gemma4:26b|mistral-small3.2:24b deepseek-r1:14b"
  elif [ "$VRAM_MB" -ge 40000 ]; then MODELS="qwen3.6:27b-coding gpt-oss:20b gemma4:26b deepseek-r1:14b qwen3-vl:8b qwen3.5:9b granite4.2:3b"
  elif [ "$VRAM_MB" -ge 22000 ]; then MODELS="qwen3.6:27b-coding gpt-oss:20b deepseek-r1:14b qwen3-vl:8b qwen3.5:9b granite4.2:3b"
  elif [ "$VRAM_MB" -ge 14000 ]; then MODELS="qwen3:14b gpt-oss:20b deepseek-r1:14b qwen3-vl:8b qwen3.5:9b granite4.2:3b"
  else MODELS="qwen3.5:9b qwen3:8b gemma4:e4b|qwen3-vl:8b granite4.2:3b|lfm3:1.7b"
  fi
fi
if has_server ollama; then
  API="http://$LISTEN:11434"
  free_gb() { g=$(df -Pk "$BIG" 2>/dev/null | awk 'NR==2 {print int($4/1048576)}'); echo "${g:-999}"; }
  # Pulled and answers a one-word prompt on this GPU.
  try_model() {
    $PULL "$1" || return 1
    curl -fs --max-time 600 "$API/api/generate" -d "{\"model\":\"$1\",\"prompt\":\"Say ok.\",\"stream\":false,\"options\":{\"num_predict\":4}}" >/dev/null && return 0
    echo "$1 downloaded but won't run here; removing it."
    curl -fs -X DELETE "$API/api/delete" -d "{\"model\":\"$1\"}" >/dev/null || true
    return 1
  }
  GOT=""; MISSED=""
  for slot in $MODELS; do
    if [ "$(free_gb)" -lt 12 ]; then
      echo "Only $(free_gb) GB of disk left, so $slot is skipped. Free some space and pull it later (ocadox vps pull-model)."
      MISSED="$MISSED $slot"; continue
    fi
    done_slot=""
    for m in $(echo "$slot" | tr '|' ' '); do
      say "Pulling $m (this can take a while)"
      case " $GOT " in *" $m "*) done_slot=yes; break ;; esac
      if try_model "$m"; then GOT="$GOT $m"; done_slot=yes; break; fi
      echo "Couldn't use $m here."
    done
    [ -n "$done_slot" ] || MISSED="$MISSED $slot"
  done
  # Unload them all again; Ocadox loads what each step needs.
  for m in $GOT; do curl -fs "$API/api/generate" -d "{\"model\":\"$m\",\"keep_alive\":0}" >/dev/null || true; done
  say "Models ready:${GOT:- none}"
  [ -z "$MISSED" ] || echo "Not pulled:$MISSED"
fi

# 4b. llama.cpp, with llama-swap switching between its models -----------------
if has_server llamacpp; then
  [ "$KIND" = server ] || fail "llama.cpp here needs Docker or a build, which a pod can't do. Use SERVERS=ollama in a pod."
  if [ -z "${LLAMACPP_MODELS:-}" ]; then
    if [ "$IS_K80" = yes ]; then LLAMACPP_MODELS="unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF/Qwen3-Coder-30B-A3B-Instruct-Q4_K_M.gguf"
    elif [ "$VRAM_MB" -ge 22000 ]; then LLAMACPP_MODELS="unsloth/Qwen3-32B-GGUF/Qwen3-32B-Q4_K_M.gguf"
    else LLAMACPP_MODELS="unsloth/Qwen3-14B-GGUF/Qwen3-14B-Q4_K_M.gguf"
    fi
  fi
  MODEL_DIR="$BIG/ocadox-models"
  move_to_data /var/lib/ocadox-models "$MODEL_DIR"
  mkdir -p "$MODEL_DIR" /etc/ocadox
  if [ "$IS_K80" = yes ]; then
    build_k80 https://github.com/ggml-org/llama.cpp llama-server /opt/ocadox-llama-k80 "" "$(llamacpp_k80_commit)" || fail "llama.cpp didn't build for the K80. SERVERS=ollama still works."
  else
    docker_gpu
    docker pull ghcr.io/ggml-org/llama.cpp:server-cuda
  fi
  if ! need llama-swap; then
    say "Installing llama-swap"
    url="$(curl -fsSL --retry 5 --retry-delay 5 --retry-connrefused https://api.github.com/repos/mostlygeek/llama-swap/releases/latest | grep -o 'https://[^"]*linux_amd64\.tar\.gz' | head -1)"
    [ -n "$url" ] || fail "Couldn't find llama-swap's download."
    # Download first, retrying (a refused connection is often a brief blip),
    # so a failed download says so instead of tar choking on nothing.
    curl -fsSL --retry 5 --retry-delay 5 --retry-connrefused -o /tmp/llama-swap.tar.gz "$url" \
      || fail "Couldn't download llama-swap from GitHub. Check this server can reach it (curl -sI https://github.com), then run the setup again."
    tar -xzf /tmp/llama-swap.tar.gz -C /usr/local/bin llama-swap || fail "llama-swap's download was damaged. Run the setup again."
    rm -f /tmp/llama-swap.tar.gz
  fi
  echo "models:" > /etc/ocadox/llama-swap.yaml
  : > /etc/ocadox/gguf-sources
  for spec in $LLAMACPP_MODELS; do
    grep -qx "$spec" /etc/ocadox/gguf-sources || echo "$spec" >> /etc/ocadox/gguf-sources
    file="$(basename "$spec")"; repo="$(dirname "$spec")"; name="${file%.gguf}"
    if [ ! -s "$MODEL_DIR/$file" ]; then
      say "Downloading $file (this can take a while)"
      curl -fL --retry 3 -o "$MODEL_DIR/$file.part" "https://huggingface.co/$repo/resolve/main/$file" && mv "$MODEL_DIR/$file.part" "$MODEL_DIR/$file" || { echo "Couldn't download $spec; skipping it."; continue; }
    fi
    if [ "$IS_K80" = yes ]; then
      cmd="/opt/ocadox-llama-k80/llama-server-k80 --host 127.0.0.1 --port \${PORT} -m $MODEL_DIR/$file -ngl 99 -c 16384 --jinja"
      stop=""
    else
      cmd="docker run --rm --gpus all --name ocadox-llama-\${PORT} -p 127.0.0.1:\${PORT}:\${PORT} -v $MODEL_DIR:/models ghcr.io/ggml-org/llama.cpp:server-cuda --host 0.0.0.0 --port \${PORT} -m /models/$file -ngl 99 -c 16384 --jinja"
      stop="docker stop ocadox-llama-\${PORT}"
    fi
    { echo "  \"$name\":"; echo "    cmd: $cmd"; [ -n "$stop" ] && echo "    cmdStop: $stop"; echo "    ttl: 900"; } >> /etc/ocadox/llama-swap.yaml
  done
  cat > /etc/systemd/system/ocadox-llama-swap.service <<EOF
[Unit]
Description=llama-swap (llama.cpp models for Ocadox, over Tailscale)
After=network-online.target tailscaled.service docker.service
Wants=tailscaled.service
[Service]
ExecStartPre=/bin/sh -c 'for i in \$(seq 1 60); do tailscale ip -4 >/dev/null 2>&1 && exit 0; sleep 1; done; exit 1'
ExecStart=/usr/local/bin/llama-swap --config /etc/ocadox/llama-swap.yaml --listen $LISTEN:8080
Restart=on-failure
[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable ocadox-llama-swap >/dev/null
  systemctl restart ocadox-llama-swap
  echo "llama.cpp models (through llama-swap) on $LISTEN:8080"
fi

# 4c. vLLM (newer GPUs) ---------------------------------------------------------
if has_server vllm; then
  [ "$IS_K80" != yes ] || fail "vLLM needs a newer GPU than a K80 (compute capability 7.0 or more). Use SERVERS=\"ollama llamacpp\" there."
  docker_gpu
  if [ -z "${VLLM_MODEL:-}" ]; then
    if [ "$VRAM_MB" -ge 40000 ]; then VLLM_MODEL="Qwen/Qwen3-32B-AWQ"; else VLLM_MODEL="Qwen/Qwen3-14B-AWQ"; fi
  fi
  say "Starting vLLM with $VLLM_MODEL on $LISTEN:8000 (it downloads the model first)"
  docker rm -f ocadox-vllm >/dev/null 2>&1 || true
  docker run -d --name ocadox-vllm --restart unless-stopped --gpus all --ipc=host \
    -p "$LISTEN:8000:8000" -v vllm-cache:/root/.cache/huggingface \
    vllm/vllm-openai:latest --model "$VLLM_MODEL" --max-model-len 16384
fi

# 5. Ocadox's node ------------------------------------------------------------
if ! need ocadox && [ ! -x /usr/local/bin/ocadox ]; then
  say "Installing the ocadox command"
  curl -fsSL https://raw.githubusercontent.com/kennethyork/Ocadox/main/install.sh | OCADOX_DIR=/usr/local/bin sh
fi
OCADOX="$(command -v ocadox || echo /usr/local/bin/ocadox)"
NODE_ARGS="node --port=$NODE_PORT --bind=$LISTEN"
has_server ollama && NODE_ARGS="$NODE_ARGS --ollama=http://$LISTEN:11434"
if [ "$KIND" = server ]; then
  cat > /etc/systemd/system/ocadox-node.service <<EOF
[Unit]
Description=Ocadox node (runs your Ocadox models on this GPU, over Tailscale)
After=network-online.target tailscaled.service docker.service ollama.service
Wants=network-online.target tailscaled.service

[Service]
Environment=HOME=/root
ExecStartPre=/bin/sh -c 'for i in \$(seq 1 60); do tailscale ip -4 >/dev/null 2>&1 && exit 0; sleep 1; done; exit 1'
ExecStart=$OCADOX $NODE_ARGS
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable ocadox-node >/dev/null
  systemctl restart ocadox-node
else
  pkill -f "ocadox node" 2>/dev/null || true
  HOME=/root nohup "$OCADOX" $NODE_ARGS >/var/log/ocadox-node.log 2>&1 &
fi
for i in $(seq 1 20); do [ -s /root/.ocadox-node-token ] && break; sleep 1; done
TOKEN="$(cat /root/.ocadox-node-token 2>/dev/null || echo "see the node's log")"

# 6. Ocadox itself, all the time (SERVER=1) ------------------------------------
if [ "${SERVER:-}" = 1 ]; then
  [ "$KIND" = server ] || fail "Ocadox all the time needs a VPS (with systemd), not a pod that stops."
  OCADOX_PORT="${OCADOX_PORT:-7879}"
  need git || apt_install git
  [ -n "$(git config --global user.name || true)" ] || git config --global user.name "Ocadox on $(hostname)"
  [ -n "$(git config --global user.email || true)" ] || git config --global user.email "ocadox@$(hostname)"
  if [ -n "${REPO:-}" ]; then
    WS="${WORKSPACE:-/root/ocadox/projects/$(basename "$REPO" .git)}"
    [ -d "$WS/.git" ] || { say "Cloning $REPO"; git clone "$REPO" "$WS"; }
  else
    WS="${WORKSPACE:-/root/ocadox/projects/main}"
    if [ ! -d "$WS/.git" ]; then
      mkdir -p "$WS" && git -C "$WS" init -q && echo "# main" > "$WS/README.md" && git -C "$WS" add . && git -C "$WS" commit -qm "Start"
    fi
  fi
  # Your PC can push the project straight into this copy (ocadox vps push).
  git -C "$WS" config receive.denyCurrentBranch updateInstead
  say "Setting up Ocadox in $WS, with the models on this GPU"
  ( cd "$WS" && OLLAMA_HOST="http://$LISTEN:11434" "$OCADOX" setup --yes --only-pulled --workspace="$WS" ) || fail "ocadox setup didn't finish. Run it again by hand: cd $WS && OLLAMA_HOST=http://$LISTEN:11434 ocadox setup"
  if [ -n "${PACK:-}" ]; then
    if [ -f "$PACK" ]; then
      say "Bringing over what your PC's brain learned"
      "$OCADOX" pack import "$PACK" --yes --no-lineup --no-adapters --workspace="$WS" >/dev/null && echo "Imported scores, lessons and commands from $PACK."
    else
      echo "PACK=$PACK isn't a file here; skipping it."
    fi
  fi
  # Images on the K80: stable-diffusion.cpp built for it (CUDA 11.4, arch 37)
  # in ollama37's build image, with the CUDA libraries it needs beside it.
  # (Voices and music use PyTorch, which no longer supports the K80: Ocadox
  # runs those on this server's processor instead.)
  if [ "$IS_K80" = yes ] && [ "${IMAGES:-1}" = 1 ]; then
    SD=/opt/ocadox-sd-k80
    build_k80 https://github.com/leejet/stable-diffusion.cpp sd-cli "$SD" || echo "Images won't run on this server; everything else does."
    if [ -x "$SD/sd-cli-k80" ] && "$SD/sd-cli-k80" --help 2>&1 | grep -qi "usage"; then
      need python3 || apt_install python3
      # Point Ocadox at it, and give a slow card more time per image.
      python3 - "$WS/ocadox.config.json" "$SD/sd-cli-k80" <<'PY'
import json, sys
p, b = sys.argv[1], sys.argv[2]
c = json.load(open(p))
m = c.setdefault("media", {})
m["bin"] = b
m["timeout_secs"] = max(int(m.get("timeout_secs", 1800)), 5400)
json.dump(c, open(p, "w"), indent=2)
PY
      echo "Images and video will run on the K80 (slowly: minutes per image, an hour or more per short video)."
    fi
    # Voices on the K80: kokoro.cpp built for it (Qwen3-TTS needs PyTorch, which
    # dropped the K80, so it would run on the processor). espeak-ng reads the text.
    KO=/opt/ocadox-kokoro-k80
    apt_install libespeak-ng1 espeak-ng-data >/dev/null 2>&1 || true
    if build_k80 https://github.com/simonfxr/kokoro.cpp kokoro-cli "$KO" "espeak-ng-devel/libespeak-ng-dev" && "$KO/kokoro-cli-k80" --help 2>&1 | grep -qi "usage"; then
      python3 - "$WS/ocadox.config.json" "$KO/kokoro-cli-k80" <<'PY'
import json, sys
p, b = sys.argv[1], sys.argv[2]
c = json.load(open(p))
c.setdefault("audio", {})["kokoro_bin"] = b
json.dump(c, open(p, "w"), indent=2)
PY
      echo "Voices will run on the K80 (Kokoro, 54 built-in voices)."
    else
      echo "Kokoro couldn't be built for the K80, so voices run on the processor (Qwen3-TTS), more slowly."
    fi
    # Download what they use now, rather than on the first request.
    FREE_GB=$(df -Pk /root | awk 'NR==2 {print int($4/1048576)}')
    if [ "${FREE_GB:-0}" -ge 30 ]; then
      say "Downloading the K80's image, video and voice models (about 22 GB)"
      (cd "$WS" && OCADOX_HOME=/root/.ocadox "$OCADOX" media setup k80-image,k80-video) || echo "The image and video models didn't all download; Ocadox fetches the rest on first use."
      [ -x "$KO/kokoro-cli-k80" ] && { (cd "$WS" && OCADOX_HOME=/root/.ocadox "$OCADOX" audio setup kokoro) || echo "Kokoro's voices didn't download; run: ocadox audio setup kokoro"; }
    else
      echo "Only ${FREE_GB:-?} GB of disk left, so the image, video and voice models weren't downloaded. Free space, then run: ocadox media setup k80-image,k80-video and ocadox audio setup kokoro"
    fi
  fi

  cat > /etc/systemd/system/ocadox.service <<EOF
[Unit]
Description=Ocadox (runs all the time; use it from your phone or browser over Tailscale)
After=network-online.target tailscaled.service docker.service ollama.service ocadox-node.service
Wants=network-online.target tailscaled.service

[Service]
Environment=HOME=/root
Environment=OLLAMA_HOST=http://$LISTEN:11434
WorkingDirectory=$WS
ExecStartPre=/bin/sh -c 'for i in \$(seq 1 60); do tailscale ip -4 >/dev/null 2>&1 && exit 0; sleep 1; done; exit 1'
ExecStart=$OCADOX serve --bind=tailscale --port=$OCADOX_PORT --workspace=$WS
Restart=on-failure
RestartSec=5

[Install]
WantedBy=multi-user.target
EOF
  systemctl daemon-reload
  systemctl enable ocadox >/dev/null
  systemctl restart ocadox
  for i in $(seq 1 20); do curl -fs "http://$LISTEN:$OCADOX_PORT/" >/dev/null && break; sleep 1; done
  say "Ocadox runs here now, all the time"
  ( cd "$WS" && "$OCADOX" pair --port="$OCADOX_PORT" --workspace="$WS" ) || true
  cat <<EOF

Scan that with the Ocadox phone app (or open the link in a browser on any of
your Tailscale devices). It keeps working with your PC off: tasks, workers,
routines and Telegram all run here. Your project is in $WS; push and pull
with git to sync it with your PC (give it access first, e.g. gh auth login).
More projects: clone them under /root/ocadox/projects and run
  ocadox serve --bind=tailscale --port=<another port> --workspace=<folder>
EOF
fi

say "Done. This GPU is ready to run your Ocadox models."
cat <<EOF

On your PC (signed in to the same Tailscale), add it:

  ocadox machines add http://$TS:$NODE_PORT $TOKEN

or in the app: Limits > Machines > Add a machine, with
  Address: http://$TS:$NODE_PORT
  Token:   $TOKEN

Then choose where models run: Limits > Machines > Models run on, or
  ocadox machines local off     (only on your other machines; the 3090 stays free)

More models:  $PULL <model>
EOF
if [ "$KIND" = pod ]; then
  cat <<EOF

This is a pod: Ollama, Tailscale and the node run until it stops. When it
restarts, run this script again (or put it in the pod's start command, with
TS_AUTHKEY set). Pulled models stay if /root/.ollama is on its volume.
EOF
fi

# For Ocadox on your PC (it set this up over SSH): what it needs to add this machine.
printf 'OCADOX-RESULT {"tailscale":"%s","node":"http://%s:%s","token":"%s","kind":"%s","k80":"%s","servers":"%s","ocadox":"%s","workspace":"%s"}\n' \
  "$TS" "$TS" "$NODE_PORT" "$TOKEN" "$KIND" "$IS_K80" "$SERVERS" \
  "$( [ "${SERVER:-}" = 1 ] && echo "http://$TS:${OCADOX_PORT:-7879}" )" "${WS:-}"
