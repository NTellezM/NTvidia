#!/usr/bin/env bash
# NTvidia — Script de instalación
# Uso: sudo ./install.sh
# Requiere: Rust, GCC, nvidia-smi disponible

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GREEN='\033[0;32m'; YELLOW='\033[1;33m'; NC='\033[0m'

info()  { echo -e "${GREEN}[ntvidia]${NC} $*"; }
warn()  { echo -e "${YELLOW}[warn]${NC} $*"; }

[[ $EUID -ne 0 ]] && { echo "Ejecutar con sudo"; exit 1; }

# ── Verificaciones ─────────────────────────────────────────────────────────
info "Verificando dependencias..."
command -v nvidia-smi >/dev/null || { warn "nvidia-smi no encontrado"; exit 1; }
CARGO_BIN="/home/${SUDO_USER:-$USER}/.cargo/bin/cargo"
command -v cargo &>/dev/null || [[ -x "$CARGO_BIN" ]] || { warn "Rust/cargo no encontrado — instala con: curl https://sh.rustup.rs | sh"; exit 1; }
export PATH="$PATH:/home/${SUDO_USER:-$USER}/.cargo/bin"
command -v gcc        >/dev/null || apt-get install -y gcc

REAL_USER="${SUDO_USER:-$USER}"
info "Instalando para usuario: $REAL_USER"

# ── 1. Compilar daemon Rust ────────────────────────────────────────────────
info "Compilando daemon Rust..."
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$PROJECT_DIR"
sudo -u "$REAL_USER" env PATH="$PATH:/home/$REAL_USER/.cargo/bin" cargo build --release 2>&1 | tail -5
cp target/release/ntvidia /usr/local/sbin/ntvidia
chmod 755 /usr/local/sbin/ntvidia
info "Daemon instalado en /usr/local/sbin/ntvidia"

# ── 2. Compilar preload shim ───────────────────────────────────────────────
info "Compilando preload shim..."
gcc -O2 -shared -fPIC \
    -o /usr/local/lib/ntvidia_preload.so \
    "$SCRIPT_DIR/preload/ntvidia_preload.c"
ldconfig
info "Shim instalado en /usr/local/lib/ntvidia_preload.so"

# ── 3. Crear directorio de runtime ────────────────────────────────────────
mkdir -p /run/ntvidia/scores
chmod 777 /run/ntvidia/scores
info "Directorio /run/ntvidia/scores creado"

# ── 4. Systemd service ────────────────────────────────────────────────────
cat > /etc/systemd/system/ntvidia.service << 'EOF'
[Unit]
Description=NTvidia Gaussian GPU Scheduler
After=multi-user.target nvidia-persistenced.service
Wants=nvidia-persistenced.service

[Service]
Type=simple
ExecStartPre=/bin/mkdir -p /run/ntvidia/scores
ExecStartPre=/bin/chmod 777 /run/ntvidia/scores
ExecStart=/usr/local/sbin/ntvidia
Restart=on-failure
RestartSec=3
RuntimeDirectory=ntvidia
RuntimeDirectoryMode=0755

[Install]
WantedBy=multi-user.target
EOF

systemctl daemon-reload
systemctl enable ntvidia.service
systemctl start  ntvidia.service
info "Servicio systemd activo"

# ── 5. Instalar ntvidia-ctl ───────────────────────────────────────────────
cp "$PROJECT_DIR/scripts/ntvidia-ctl" /usr/local/bin/ntvidia-ctl
chmod 755 /usr/local/bin/ntvidia-ctl
info "ntvidia-ctl instalado en /usr/local/bin/ntvidia-ctl"

# ── 6. Activar ld.so.preload ──────────────────────────────────────────────
PRELOAD_ENTRY="/usr/local/lib/ntvidia_preload.so"
if ! grep -qF "$PRELOAD_ENTRY" /etc/ld.so.preload 2>/dev/null; then
    echo "$PRELOAD_ENTRY" >> /etc/ld.so.preload
    info "Activado en /etc/ld.so.preload"
else
    info "Ya estaba en /etc/ld.so.preload"
fi

# ── 7. Estado ─────────────────────────────────────────────────────────────
echo ""
info "Instalación completa. Estado:"
systemctl status ntvidia.service --no-pager -l | head -15
echo ""
info "Para ver logs en vivo:    journalctl -fu ntvidia"
info "Para desactivar PRIME:    sudo systemctl stop ntvidia && sudo sed -i '/ntvidia_preload/d' /etc/ld.so.preload"
info "Para debug por proceso:   NTVIDIA_DEBUG=1 blender"
