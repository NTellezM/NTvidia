// NTvidia Daemon v2 — Rust
//
// Diseño: aprendizaje por observación real, sin lista hardcodeada.
//
// Señal primaria: /proc/PID/fd — si un proceso tiene abierto /dev/nvidia*
//                 está usando GPU. Eso sube su gpu_rate_ema.
// Señal secundaria: nvidia-smi VRAM usage (compute/CUDA)
//
// Flujo:
//   1. App arranca → Intel por defecto (score = 0)
//   2. Daemon detecta que abrió /dev/nvidia* → gpu_rate_ema sube
//   3. EMA cruza umbral → score escrito en /run/ntvidia/scores/
//   4. Próximo arranque → preload shim lee score → activa PRIME
//
// Persistencia: /var/lib/ntvidia/learned.csv
//   Scores sobreviven reinicios.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

const MU: f64          = -0.10;
const SIGMA_MIN: f64   =  0.15;
const SIGMA_MAX: f64   =  0.50;
const ALPHA_SIGMA: f64 =  0.60;
const ALPHA_EMA: f64   =  0.35;

const GPU_THRESHOLD: f64  = 0.50;
const DECAY_RATE: f64     = 0.98;  // 0.98^100 ≈ 0.13 (~80s para olvidar)
const CYCLE_MS: u64       = 800;
const SAVE_EVERY: u64     = 75;    // Guardar cada ~60s

const SCORES_DIR: &str   = "/run/ntvidia/scores";
const LEARNED_FILE: &str = "/var/lib/ntvidia/learned.csv";

#[derive(Debug, Clone, PartialEq)]
enum ProcClass { Kernel, System, User }

impl ProcClass {
    fn x_priv(&self) -> f64 {
        match self {
            ProcClass::Kernel => -0.30,
            ProcClass::System => -0.10,
            ProcClass::User   =>  0.20,
        }
    }
    fn from_comm(comm: &str, uid: u32) -> Self {
        if uid == 0
            || comm.starts_with("kworker")
            || comm.starts_with("irq")
            || comm.starts_with("rcu")
            || comm.starts_with("migration")
            || comm.starts_with("ksoftirq")
            || comm.starts_with("idle_inject")
        { return ProcClass::Kernel; }
        if uid < 1000 { return ProcClass::System; }
        ProcClass::User
    }
}

#[derive(Debug, Clone)]
struct ProcState {
    comm: String,
    uid: u32,
    x_pos: f64,
    density: f64,
    gpu_rate_ema: f64,
    use_gpu: bool,
    sigma: f64,
    nvidia_detections: u64,
    last_seen: Instant,
}

impl ProcState {
    fn new(comm: &str, uid: u32) -> Self {
        let class = ProcClass::from_comm(comm, uid);
        let x_pos = compute_x(0.0, class.x_priv());
        let sigma = (SIGMA_MIN + SIGMA_MAX) / 2.0;
        ProcState {
            comm: comm.to_string(), uid,
            x_pos, density: gaussian(x_pos, sigma),
            gpu_rate_ema: 0.0, use_gpu: false, sigma,
            nvidia_detections: 0, last_seen: Instant::now(),
        }
    }

    fn new_with_ema(comm: &str, uid: u32, ema: f64) -> Self {
        let mut s = ProcState::new(comm, uid);
        s.gpu_rate_ema = ema;
        let class = ProcClass::from_comm(comm, uid);
        s.x_pos = compute_x(ema, class.x_priv());
        s.density = gaussian(s.x_pos, s.sigma);
        s.use_gpu = s.x_pos > GPU_THRESHOLD;
        s
    }

    fn update(&mut self, gpu_signal: f64, proc_count: usize) {
        let class = ProcClass::from_comm(&self.comm, self.uid);
        if class != ProcClass::User { self.use_gpu = false; return; }

        self.gpu_rate_ema = (1.0 - ALPHA_EMA) * self.gpu_rate_ema
                          + ALPHA_EMA * gpu_signal;
        self.x_pos = compute_x(self.gpu_rate_ema, class.x_priv());

        let n = proc_count as f64;
        let sigma_target = SIGMA_MIN + (n / 16.0).min(1.0) * (SIGMA_MAX - SIGMA_MIN);
        self.sigma = (self.sigma + ALPHA_SIGMA * (sigma_target - self.sigma))
                     .clamp(SIGMA_MIN, SIGMA_MAX);
        self.density = gaussian(self.x_pos, self.sigma);
        self.use_gpu = self.x_pos > GPU_THRESHOLD;
        self.last_seen = Instant::now();
    }

    fn decay(&mut self, proc_count: usize) {
        let class = ProcClass::from_comm(&self.comm, self.uid);
        if class != ProcClass::User { return; }
        let decayed = self.gpu_rate_ema * DECAY_RATE;
        self.update(decayed, proc_count);
    }
}

fn compute_x(gpu_rate: f64, x_priv: f64) -> f64 {
    (0.60 * gpu_rate + 0.40 * x_priv).clamp(-1.0, 1.0)
}

fn gaussian(x: f64, sigma: f64) -> f64 {
    (-(x - MU).powi(2) / (2.0 * sigma * sigma)).exp()
}

// Señal primaria: procesos con /dev/nvidia* abierto
fn scan_nvidia_fd_users() -> HashMap<String, u32> {
    let mut result: HashMap<String, u32> = HashMap::new();
    let Ok(proc_dir) = fs::read_dir("/proc") else { return result };

    for entry in proc_dir.flatten() {
        let name = entry.file_name();
        let pid_str = name.to_string_lossy();
        if !pid_str.chars().all(|c| c.is_ascii_digit()) { continue; }

        let fd_dir = format!("/proc/{}/fd", pid_str);
        let Ok(fds) = fs::read_dir(&fd_dir) else { continue };

        let mut uses_nvidia = false;
        for fd in fds.flatten() {
            if let Ok(target) = fs::read_link(fd.path()) {
                if target.to_string_lossy().contains("/dev/nvidia") {
                    uses_nvidia = true;
                    break;
                }
            }
        }

        if uses_nvidia {
            let uid = read_proc_uid(&pid_str).unwrap_or(1000);
            if let Ok(comm) = fs::read_to_string(format!("/proc/{}/comm", pid_str)) {
                let comm = comm.trim().to_string();
                result.entry(comm).and_modify(|u| {
                    if uid > *u { *u = uid; }
                }).or_insert(uid);
            }
        }
    }
    result
}

#[derive(Debug, Default)]
struct GpuMetrics {
    util_pct: f64,
    mem_used_mib: f64,
    mem_total_mib: f64,
    compute_procs: Vec<(u32, String)>,
}

fn query_nvidia_smi() -> Option<GpuMetrics> {
    let out = Command::new("nvidia-smi")
        .args(["--query-gpu=utilization.gpu,memory.used,memory.total",
               "--format=csv,noheader,nounits"])
        .output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let parts: Vec<&str> = s.trim().split(',').collect();
    if parts.len() < 3 { return None; }
    let util  = parts[0].trim().parse::<f64>().ok()? / 100.0;
    let used  = parts[1].trim().parse::<f64>().ok()?;
    let total = parts[2].trim().parse::<f64>().ok()?;

    let out2 = Command::new("nvidia-smi")
        .args(["--query-compute-apps=pid,process_name", "--format=csv,noheader"])
        .output().ok()?;
    let mut procs = Vec::new();
    for line in String::from_utf8_lossy(&out2.stdout).lines() {
        let p: Vec<&str> = line.splitn(2, ',').collect();
        if p.len() == 2 {
            if let Ok(pid) = p[0].trim().parse::<u32>() {
                let name = Path::new(p[1].trim())
                    .file_name().unwrap_or_default()
                    .to_string_lossy().to_string();
                procs.push((pid, name));
            }
        }
    }
    Some(GpuMetrics { util_pct: util, mem_used_mib: used,
                      mem_total_mib: total, compute_procs: procs })
}

fn load_learned(states: &mut HashMap<String, ProcState>) {
    let Ok(content) = fs::read_to_string(LEARNED_FILE) else { return };
    let mut loaded = 0u32;
    for line in content.lines() {
        if line.starts_with('#') || line.is_empty() { continue; }
        let parts: Vec<&str> = line.splitn(3, ',').collect();
        if parts.len() < 2 { continue; }
        let comm = parts[0].trim();
        let Ok(ema) = parts[1].trim().parse::<f64>() else { continue };
        let uid: u32 = parts.get(2)
            .and_then(|s| s.trim().parse().ok()).unwrap_or(1000);
        if ema > 0.01 {
            states.entry(comm.to_string())
                .or_insert_with(|| ProcState::new_with_ema(comm, uid, ema));
            loaded += 1;
        }
    }
    if loaded > 0 {
        eprintln!("[ntvidia] {} scores cargados desde {}", loaded, LEARNED_FILE);
    }
}

fn save_learned(states: &HashMap<String, ProcState>) {
    if let Some(parent) = Path::new(LEARNED_FILE).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut lines = String::from("# NTvidia learned scores — comm,gpu_rate_ema,uid\n");
    let mut entries: Vec<_> = states.values()
        .filter(|s| s.gpu_rate_ema > 0.01).collect();
    entries.sort_by(|a, b| b.gpu_rate_ema.partial_cmp(&a.gpu_rate_ema).unwrap());
    for s in entries {
        lines.push_str(&format!("{},{:.4},{}\n", s.comm, s.gpu_rate_ema, s.uid));
    }
    let _ = fs::write(LEARNED_FILE, lines);
}

fn write_score(comm: &str, state: &ProcState) {
    let _ = fs::create_dir_all(SCORES_DIR);
    let safe: String = comm.chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let content = format!(
        "use_gpu={}\nx={:.4}\ndensity={:.4}\ngpu_ema={:.4}\nsigma={:.4}\n",
        state.use_gpu as u8, state.x_pos, state.density,
        state.gpu_rate_ema, state.sigma,
    );
    let _ = fs::write(Path::new(SCORES_DIR).join(&safe), content);
}

fn print_status(states: &HashMap<String, ProcState>, gpu: &GpuMetrics,
                nvidia_users: &HashMap<String, u32>) {
    let gpu_count = states.values().filter(|s| s.use_gpu).count();
    println!(
        "\n[ntvidia] GPU util={:.0}% mem={:.0}/{:.0}MiB | RTX={} | nvidia_fd={}",
        gpu.util_pct * 100.0, gpu.mem_used_mib, gpu.mem_total_mib,
        gpu_count, nvidia_users.len()
    );
    println!("{:<20} {:>7} {:>8} {:>9} {:>10}",
             "comm", "x", "gpu_ema", "nvidia_fd", "decisión");
    println!("{}", "-".repeat(60));

    let mut interesting: Vec<_> = states.values()
        .filter(|s| s.gpu_rate_ema > 0.01 || s.use_gpu
                 || nvidia_users.contains_key(&s.comm))
        .collect();
    interesting.sort_by(|a, b| b.gpu_rate_ema.partial_cmp(&a.gpu_rate_ema).unwrap());

    for s in interesting.iter().take(15) {
        let fd_mark = if nvidia_users.contains_key(&s.comm) { "✓" } else { "" };
        println!("{:<20} {:>+7.3} {:>8.4} {:>9} {:>10}",
            &s.comm[..s.comm.len().min(20)],
            s.x_pos, s.gpu_rate_ema, fd_mark,
            if s.use_gpu { "✓ RTX" } else { "Intel" }
        );
    }
    if interesting.is_empty() {
        println!("  (ningún proceso con señal GPU detectada aún — usa una app)");
    }
}

fn main() {
    eprintln!("[ntvidia] v2 — aprendizaje por /proc/PID/fd | μ={} umbral={}",
              MU, GPU_THRESHOLD);
    let _ = fs::create_dir_all(SCORES_DIR);

    let mut states: HashMap<String, ProcState> = HashMap::new();
    let mut cycle: u64 = 0;

    load_learned(&mut states);
    for (comm, s) in &states {
        write_score(comm, s);
    }

    loop {
        let t0 = Instant::now();
        let gpu = query_nvidia_smi().unwrap_or_default();
        let nvidia_fd_users = scan_nvidia_fd_users();

        // Señal primaria: fd abierto = usando GPU ahora
        let proc_count_fd = states.len();
        for (comm, uid) in &nvidia_fd_users {
            let entry = states.entry(comm.clone())
                .or_insert_with(|| ProcState::new(comm, *uid));
            entry.uid = *uid;
            entry.nvidia_detections += 1;
            entry.update(1.0, proc_count_fd);
            write_score(comm, entry);
        }

        // Señal secundaria: CUDA/compute
        let proc_count = states.len();
        for (_pid, name) in &gpu.compute_procs {
            if !nvidia_fd_users.contains_key(name) {
                let entry = states.entry(name.clone())
                    .or_insert_with(|| ProcState::new(name, 1000));
                entry.update(gpu.util_pct.max(0.5), proc_count);
                write_score(name, entry);
            }
        }

        // Decay para inactivos
        let keys: Vec<String> = states.keys().cloned().collect();
        let proc_count2 = states.len();
        for key in &keys {
            let is_active = nvidia_fd_users.contains_key(key)
                || gpu.compute_procs.iter().any(|(_, n)| n == key);
            if !is_active {
                if let Some(s) = states.get_mut(key) {
                    let prev = s.use_gpu;
                    s.decay(proc_count2);
                    if s.use_gpu != prev { write_score(key, s); }
                }
            }
        }

        read_proc_new_comms(&mut states);

        if cycle % 10 == 0 {
            print_status(&states, &gpu, &nvidia_fd_users);
        }
        if cycle % SAVE_EVERY == 0 && cycle > 0 {
            save_learned(&states);
            eprintln!("[ntvidia] scores guardados en {}", LEARNED_FILE);
        }

        cycle += 1;
        thread::sleep(Duration::from_millis(CYCLE_MS).saturating_sub(t0.elapsed()));
    }
}

fn read_proc_new_comms(states: &mut HashMap<String, ProcState>) {
    let Ok(entries) = fs::read_dir("/proc") else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid_str = name.to_string_lossy();
        if !pid_str.chars().all(|c| c.is_ascii_digit()) { continue; }
        let Ok(comm) = fs::read_to_string(format!("/proc/{}/comm", pid_str)) else { continue };
        let comm = comm.trim().to_string();
        let uid = read_proc_uid(&pid_str).unwrap_or(1000);
        states.entry(comm.clone()).or_insert_with(|| {
            let s = ProcState::new(&comm, uid);
            write_score(&comm, &s);
            s
        });
    }
}

fn read_proc_uid(pid: &str) -> Option<u32> {
    let status = fs::read_to_string(format!("/proc/{}/status", pid)).ok()?;
    for line in status.lines() {
        if line.starts_with("Uid:") {
            return line.split_whitespace().nth(1)?.parse().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_gaussian_peak_at_mu() {
        let g_mu  = gaussian(MU, 0.30);
        let g_off = gaussian(MU + 0.2, 0.30);
        assert!(g_mu > g_off);
        assert!((g_mu - 1.0).abs() < 1e-10);
    }

    #[test]
    fn test_gaussian_range() {
        for x in [-1.0_f64, -0.5, 0.0, 0.5, 1.0] {
            let g = gaussian(x, 0.30);
            assert!(g >= 0.0 && g <= 1.0);
        }
    }

    #[test]
    fn test_compute_x_bounds() {
        for (gpu, priv_) in [(0.0_f64, -0.30_f64), (1.0, 0.20), (0.5, 0.20), (2.0, 1.0)] {
            let x = compute_x(gpu, priv_);
            assert!(x >= -1.0 && x <= 1.0);
        }
    }

    #[test]
    fn test_no_hardcoded_gpu_list() {
        // Todo proceso nuevo arranca con Intel
        let s = ProcState::new("blender", 1000);
        assert!(!s.use_gpu, "proceso nuevo debe arrancar con Intel");
        assert_eq!(s.gpu_rate_ema, 0.0);
    }

    #[test]
    fn test_learns_after_nvidia_signal() {
        let mut s = ProcState::new("blender", 1000);
        assert!(!s.use_gpu);
        for _ in 0..15 { s.update(1.0, 10); }
        assert!(s.use_gpu, "debe activar RTX tras señal GPU sostenida");
        assert!(s.x_pos > GPU_THRESHOLD);
    }

    #[test]
    fn test_decay_eventually_drops() {
        let mut s = ProcState::new("blender", 1000);
        for _ in 0..15 { s.update(1.0, 10); }
        assert!(s.use_gpu);
        for _ in 0..200 { s.decay(10); }
        assert!(!s.use_gpu, "debe volver a Intel tras decay prolongado");
    }

    #[test]
    fn test_system_never_gpu() {
        let mut s = ProcState::new("systemd", 1);
        for _ in 0..20 { s.update(1.0, 10); }
        assert!(!s.use_gpu);
    }

    #[test]
    fn test_kernel_never_gpu() {
        let mut s = ProcState::new("kworker/0:1", 0);
        s.update(1.0, 10);
        assert!(!s.use_gpu);
    }

    #[test]
    fn test_sigma_bounds() {
        let mut s = ProcState::new("test", 1000);
        for n in [0_usize, 1, 8, 16, 32, 100] {
            s.update(0.5, n);
            assert!(s.sigma >= SIGMA_MIN && s.sigma <= SIGMA_MAX);
        }
    }

    #[test]
    fn test_no_starvation() {
        for x in [-1.0_f64, -0.5, 0.0, 0.5, 1.0] {
            assert!(gaussian(x, SIGMA_MIN) > 0.0);
        }
    }

    #[test]
    fn test_ordering_property() {
        assert!(gaussian(MU + 0.05, 0.30) > gaussian(MU + 0.50, 0.30));
    }

    #[test]
    fn test_persistence_load_high_ema() {
        let s = ProcState::new_with_ema("blender", 1000, 0.95);
        assert!(s.use_gpu);
    }

    #[test]
    fn test_persistence_load_low_ema() {
        let s = ProcState::new_with_ema("sometool", 1000, 0.05);
        assert!(!s.use_gpu);
    }
}
