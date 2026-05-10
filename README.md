# NTvidia

A Linux GPU scheduler based on the Gaussian density model of the Fundamental Theorem of Topological Acoustics (V/E/T). Learns which processes use the GPU through direct observation of `/proc/PID/fd` — no hardcoded lists, no manual configuration.

---

## How it works

Every process starts on Intel by default. The daemon scans `/proc/PID/fd` every 800ms looking for processes that have `/dev/nvidia*` open. When one is detected, its `gpu_rate_ema` rises via EMA. Once it crosses the Gaussian threshold (~10 seconds of real use), the score is written to `/run/ntvidia/scores/`. The next time that process launches, the preload shim reads its score and injects the PRIME environment variables automatically before `main()` runs.

```
process starts → Intel (score=0)
       ↓
daemon detects /dev/nvidia* open
       ↓
gpu_rate_ema rises → x crosses threshold (0.50)
       ↓
score saved to /run/ntvidia/scores/
       ↓
next launch → PRIME active automatically
```

Learning persists across reboots in `/var/lib/ntvidia/learned.csv`.

---

## Mathematical model

Topological position of each process in x ∈ [−1, +1]:

```
x = 0.60 · gpu_rate_ema + 0.40 · x_priv
```

Where `x_priv` depends on process class:
- Kernel (uid=0, kworker, irq): −0.30
- System (uid < 1000): −0.10
- User (uid ≥ 1000): +0.20

Normalized Gaussian density (direct derivation from TGD-SCHED):

```
norm(x) = exp(−0.5 · ((x − μ) / σ)²)    μ = −0.10
```

Parameters:

| Constant | Value | Meaning |
|----------|-------|---------|
| `MU` | −0.10 | Gaussian center |
| `SIGMA_MIN` | 0.15 | Minimum σ |
| `SIGMA_MAX` | 0.50 | Maximum σ |
| `ALPHA_EMA` | 0.35 | Learning rate |
| `ALPHA_SIGMA` | 0.60 | σ adaptation speed |
| `GPU_THRESHOLD` | 0.50 | RTX decision threshold |
| `DECAY_RATE` | 0.98 | Decay per cycle (~80s to forget) |
| `CYCLE_MS` | 800 | Daemon cycle in ms |
| `SAVE_EVERY` | 75 | Save learned.csv every ~60s |

---

## Project structure

```
NTvidia/
├── Cargo.toml                  # Rust configuration
├── src/
│   └── main.rs                 # Main daemon (485 lines)
├── preload/
│   └── ntvidia_preload.c       # LD_PRELOAD shim (129 lines)
├── bpf/
│   └── ntvidia.bpf.c           # BPF exec tracker program (73 lines)
└── scripts/
    ├── install.sh              # Full installer
    └── ntvidia-ctl             # Management tool
```

### `src/main.rs`

Rust daemon with the main loop:

1. `query_nvidia_smi()` — global GPU metrics (util%, VRAM)
2. `scan_nvidia_fd_users()` — scans `/proc/PID/fd` for `/dev/nvidia*`
3. Updates `ProcState` for each process with active GPU signal
4. Applies soft decay to processes with no GPU signal
5. `write_score()` — writes decision to `/run/ntvidia/scores/{comm}`
6. `save_learned()` — persists scores to `/var/lib/ntvidia/learned.csv`

Key structures:
- `ProcState` — per-process state: x_pos, gpu_rate_ema, sigma, use_gpu
- `ProcClass` — classification: Kernel / System / User
- `GpuMetrics` — nvidia-smi metrics

### `preload/ntvidia_preload.c`

C shim loaded via `/etc/ld.so.preload` into every process. The constructor `__attribute__((constructor(101)))` runs before `main()` and before libGL initializes. Reads the daemon's score file and if `use_gpu=1` injects:

```
__NV_PRIME_RENDER_OFFLOAD=1
__NV_PRIME_RENDER_OFFLOAD_PROVIDER=NVIDIA-G0
__GLX_VENDOR_LIBRARY_NAME=nvidia
__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/10_nvidia.json
```

Debug variable: `NTVIDIA_DEBUG=1 <app>` prints the decision for each process.

### `bpf/ntvidia.bpf.c`

BPF program hooking `sched_process_exec` to capture every `execve()`. Sends events to the daemon via ring buffer and increments per-`comm` launch counters. Foundation for the next development phase (instant learning at process launch).

### `scripts/install.sh`

Installs all components:
1. Compiles the Rust daemon with `cargo build --release`
2. Compiles the preload shim with `gcc -O2 -shared -fPIC`
3. Creates `/run/ntvidia/scores/` with 777 permissions
4. Installs the `ntvidia.service` systemd unit
5. Installs `ntvidia-ctl` to `/usr/local/bin/`
6. Activates the shim in `/etc/ld.so.preload`

### `scripts/ntvidia-ctl`

Management tool:

```bash
ntvidia-ctl status           # Daemon and GPU status
ntvidia-ctl scores           # Show decision for each process
ntvidia-ctl add-app <name>   # Force GPU for a specific app
ntvidia-ctl remove           # Uninstall NTvidia
ntvidia-ctl debug <app>      # Launch app with decision logging
```

---

## Requirements

- Linux with NVIDIA driver installed
- `nvidia-smi` available
- Rust 1.75+ (`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`)
- GCC
- `prime-select nvidia` (dedicated GPU mode) — recommended for hybrid laptops

---

## Installation

```bash
mkdir -p ~/Projects/NTvidia/{src,preload,bpf,scripts}

cp main.rs            ~/Projects/NTvidia/src/
cp ntvidia_preload.c  ~/Projects/NTvidia/preload/
cp ntvidia.bpf.c      ~/Projects/NTvidia/bpf/
cp install.sh         ~/Projects/NTvidia/scripts/
cp ntvidia-ctl        ~/Projects/NTvidia/scripts/
cp Cargo.toml         ~/Projects/NTvidia/

cd ~/Projects/NTvidia
sudo env PATH="$PATH:$HOME/.cargo/bin" bash scripts/install.sh
```

---

## Usage

```bash
# Show which processes are using the GPU and their scores
ntvidia-ctl scores

# Live logs
journalctl -fu ntvidia

# Debug a specific app
NTVIDIA_DEBUG=1 krita

# Manually force GPU for an app
ntvidia-ctl add-app app_name

# View learning history
cat /var/lib/ntvidia/learned.csv

# Disable
ntvidia-ctl remove
```

---

## Runtime files

| Path | Contents |
|------|----------|
| `/run/ntvidia/scores/{comm}` | Current per-process score (use_gpu, x, gpu_ema) |
| `/var/lib/ntvidia/learned.csv` | Persistent learning history |
| `/usr/local/sbin/ntvidia` | Daemon binary |
| `/usr/local/lib/ntvidia_preload.so` | Compiled shim |
| `/etc/systemd/system/ntvidia.service` | Systemd unit |
| `/etc/ld.so.preload` | Activates shim in all processes |

---

## Tests

```bash
cd ~/Projects/NTvidia
cargo test
```

13 unit tests verify the model's properties:
- Gaussian in range [0,1] with maximum at μ
- x always bounded in [−1,+1]
- Every new process starts on Intel (no hardcoded list)
- Learning after sustained GPU signal
- Decay eventually drops below threshold
- System/kernel processes never activate GPU
- σ always bounded in [SIGMA_MIN, SIGMA_MAX]
- No starvation (density always > 0)
- Ordering property (process closer to μ has higher density)
- Correct loading from persistence

---

## Model origin

NTvidia is a direct application of the Fundamental Theorem of Topological Acoustics (FTAT) to GPU scheduling. The same Gaussian centered at μ=−0.10 that models voice density in a symphony within the V/E/T framework (Vibration/Echo/Tension) is used here to allocate GPU resources to operating system processes. The analogy is direct: GPU-intensive processes shift toward x>0 (user zone), reducing their Gaussian density relative to the system center, while infrastructure processes remain near μ with high density.

---

## Tested hardware

- Lenovo Y520-15IKBN
- NVIDIA GeForce GTX 1050 (2GB VRAM)
- Driver 535.288.01
- Kernel 6.8.0-110-lowlatency
- Ubuntu 24.04 LTS
- Mode `prime-select nvidia`
