# NTvidia

Scheduler de GPU para Linux basado en el modelo gaussiano del Teorema Fundamental de la Acústica Topológica (V/E/T). Aprende qué procesos usan la GPU por observación directa de `/proc/PID/fd`, sin listas hardcodeadas ni configuración manual.

---

## Cómo funciona

Todo proceso arranca con Intel por defecto. El daemon escanea `/proc/PID/fd` cada 800ms buscando procesos que tengan `/dev/nvidia*` abierto. Cuando detecta uno, sube su `gpu_rate_ema` via EMA. Al cruzar el umbral gaussiano (~10 segundos de uso real), el score queda escrito en `/run/ntvidia/scores/`. La próxima vez que ese proceso arranque, el preload shim lee su score e inyecta las variables PRIME automáticamente antes de que `main()` corra.

```
proceso arranca → Intel (score=0)
       ↓
daemon detecta /dev/nvidia* abierto
       ↓
gpu_rate_ema sube → x cruza umbral (0.50)
       ↓
score guardado en /run/ntvidia/scores/
       ↓
próximo arranque → PRIME activo automáticamente
```

El aprendizaje persiste entre reinicios en `/var/lib/ntvidia/learned.csv`.

---

## Modelo matemático

Posición topológica de cada proceso en x ∈ [−1, +1]:

```
x = 0.60 · gpu_rate_ema + 0.40 · x_priv
```

Donde `x_priv` depende de la clase del proceso:
- Kernel (uid=0, kworker, irq): −0.30
- Sistema (uid < 1000): −0.10
- Usuario (uid ≥ 1000): +0.20

Densidad gaussiana normalizada (herencia directa del TGD-SCHED):

```
norm(x) = exp(−0.5 · ((x − μ) / σ)²)    μ = −0.10
```

Parámetros:

| Constante | Valor | Significado |
|-----------|-------|-------------|
| `MU` | −0.10 | Centro de la gaussiana |
| `SIGMA_MIN` | 0.15 | σ mínimo |
| `SIGMA_MAX` | 0.50 | σ máximo |
| `ALPHA_EMA` | 0.35 | Velocidad de aprendizaje |
| `ALPHA_SIGMA` | 0.60 | Adaptación de σ |
| `GPU_THRESHOLD` | 0.50 | Umbral de decisión RTX |
| `DECAY_RATE` | 0.98 | Decay por ciclo (~80s para olvidar) |
| `CYCLE_MS` | 800 | Ciclo del daemon en ms |
| `SAVE_EVERY` | 75 | Guardar learned.csv cada ~60s |

---

## Estructura del proyecto

```
NTvidia/
├── Cargo.toml                  # Configuración Rust
├── src/
│   └── main.rs                 # Daemon principal (485 líneas)
├── preload/
│   └── ntvidia_preload.c       # LD_PRELOAD shim (129 líneas)
├── bpf/
│   └── ntvidia.bpf.c           # Programa BPF exec tracker (73 líneas)
└── scripts/
    ├── install.sh              # Instalación completa
    └── ntvidia-ctl             # Herramienta de gestión
```

### `src/main.rs`

Daemon Rust con el ciclo principal:

1. `query_nvidia_smi()` — métricas globales de GPU (util%, VRAM)
2. `scan_nvidia_fd_users()` — escanea `/proc/PID/fd` buscando `/dev/nvidia*`
3. Actualiza `ProcState` de cada proceso con señal GPU activa
4. Aplica decay suave a procesos sin señal
5. `write_score()` — escribe decisión en `/run/ntvidia/scores/{comm}`
6. `save_learned()` — persiste scores en `/var/lib/ntvidia/learned.csv`

Estructuras principales:
- `ProcState` — estado por proceso: x_pos, gpu_rate_ema, sigma, use_gpu
- `ProcClass` — clasificación: Kernel / System / User
- `GpuMetrics` — métricas de nvidia-smi

### `preload/ntvidia_preload.c`

Shim C cargado via `/etc/ld.so.preload` en todos los procesos. El constructor `__attribute__((constructor(101)))` corre antes de `main()` y antes de que libGL se inicialice. Lee el archivo de score del daemon y si `use_gpu=1` inyecta:

```
__NV_PRIME_RENDER_OFFLOAD=1
__NV_PRIME_RENDER_OFFLOAD_PROVIDER=NVIDIA-G0
__GLX_VENDOR_LIBRARY_NAME=nvidia
__EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/10_nvidia.json
```

Variable de debug: `NTVIDIA_DEBUG=1 <app>` muestra la decisión por proceso.

### `bpf/ntvidia.bpf.c`

Programa BPF que engancha `sched_process_exec` para capturar cada `execve()`. Envía eventos al daemon via ring buffer e incrementa contadores de launch por `comm`. Base para la siguiente fase de desarrollo (aprendizaje instantáneo al arrancar un proceso).

### `scripts/install.sh`

Instala todos los componentes:
1. Compila el daemon Rust con `cargo build --release`
2. Compila el preload shim con `gcc -O2 -shared -fPIC`
3. Crea `/run/ntvidia/scores/` con permisos 777
4. Instala el servicio systemd `ntvidia.service`
5. Instala `ntvidia-ctl` en `/usr/local/bin/`
6. Activa el shim en `/etc/ld.so.preload`

### `scripts/ntvidia-ctl`

Herramienta de gestión:

```bash
ntvidia-ctl status          # Estado del daemon y GPU
ntvidia-ctl scores          # Ver decisión para cada proceso
ntvidia-ctl add-app <nombre> # Forzar GPU para una app
ntvidia-ctl remove          # Desinstalar NTvidia
ntvidia-ctl debug <app>     # Lanzar app con log de decisiones
```

---

## Requisitos

- Linux con driver NVIDIA instalado
- `nvidia-smi` disponible
- Rust 1.75+ (`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`)
- GCC
- `prime-select nvidia` (modo GPU dedicada) — recomendado para laptops híbridas

---

## Instalación

```bash
mkdir -p ~/Proyectos/NTvidia/{src,preload,bpf,scripts}

cp main.rs            ~/Proyectos/NTvidia/src/
cp ntvidia_preload.c  ~/Proyectos/NTvidia/preload/
cp ntvidia.bpf.c      ~/Proyectos/NTvidia/bpf/
cp install.sh         ~/Proyectos/NTvidia/scripts/
cp ntvidia-ctl        ~/Proyectos/NTvidia/scripts/
cp Cargo.toml         ~/Proyectos/NTvidia/

cd ~/Proyectos/NTvidia
sudo env PATH="$PATH:$HOME/.cargo/bin" bash scripts/install.sh
```

---

## Uso

```bash
# Ver qué procesos están usando GPU y sus scores
ntvidia-ctl scores

# Ver logs en vivo
journalctl -fu ntvidia

# Depurar una app específica
NTVIDIA_DEBUG=1 krita

# Forzar GPU para una app manualmente
ntvidia-ctl add-app nombre_app

# Ver el historial de aprendizaje
cat /var/lib/ntvidia/learned.csv

# Desactivar
ntvidia-ctl remove
```

---

## Archivos en tiempo de ejecución

| Ruta | Contenido |
|------|-----------|
| `/run/ntvidia/scores/{comm}` | Score actual por proceso (use_gpu, x, gpu_ema) |
| `/var/lib/ntvidia/learned.csv` | Historial persistente de aprendizaje |
| `/usr/local/sbin/ntvidia` | Binario del daemon |
| `/usr/local/lib/ntvidia_preload.so` | Shim compilado |
| `/etc/systemd/system/ntvidia.service` | Servicio systemd |
| `/etc/ld.so.preload` | Activa el shim en todos los procesos |

---

## Tests

```bash
cd ~/Proyectos/NTvidia
cargo test
```

13 tests unitarios verifican las propiedades del modelo:
- Gaussiana en rango [0,1] con máximo en μ
- Bounds de x siempre en [−1,+1]
- Todo proceso nuevo arranca con Intel (sin lista hardcodeada)
- Aprendizaje tras señal GPU sostenida
- Decay eventualmente baja por debajo del umbral
- Sistema/kernel nunca activan GPU
- Bounds de σ siempre en [SIGMA_MIN, SIGMA_MAX]
- No starvation (densidad siempre > 0)
- Propiedad de ordenación (proceso más cercano a μ tiene mayor densidad)
- Carga correcta desde persistencia

---

## Origen del modelo

NTvidia es una aplicación directa del Teorema Fundamental de la Acústica Topológica (TFAT) al scheduling de GPU. La misma gaussiana centrada en μ=−0.10 que modela la densidad de voces en una sinfonía dentro del framework V/E/T (Vibración/Eco/Tensión) se usa aquí para asignar recursos de GPU a procesos del sistema operativo. La analogía es directa: los procesos intensivos en GPU se desplazan hacia x>0 (zona usuario), reduciendo su densidad gaussiana relativa al centro del sistema, mientras los procesos de infraestructura permanecen cerca de μ con alta densidad.

---

## Hardware probado

- Lenovo Y520-15IKBN
- NVIDIA GeForce GTX 1050 (2GB VRAM)
- Driver 535.288.01
- Kernel 6.8.0-110-lowlatency
- Ubuntu 24.04 LTS
- Modo `prime-select nvidia`
