/*
 * ntvidia_preload.c — NTvidia LD_PRELOAD shim
 *
 * Se carga en TODOS los procesos vía /etc/ld.so.preload.
 * En el constructor (antes de main), lee la decisión del daemon
 * para el comm actual y activa las PRIME env vars si corresponde.
 *
 * Compile:
 *   gcc -O2 -shared -fPIC -o ntvidia_preload.so ntvidia_preload.c
 *   sudo cp ntvidia_preload.so /usr/local/lib/
 *
 * Activate:
 *   echo /usr/local/lib/ntvidia_preload.so | sudo tee /etc/ld.so.preload
 *
 * Deactivate:
 *   sudo rm /etc/ld.so.preload  (o comentar la línea)
 */

#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/stat.h>

#ifndef SCORES_DIR
#define SCORES_DIR  "/run/ntvidia/scores"
#endif
#define MAX_COMM    32
#define MAX_PATH    128
#define MAX_CONTENT 512

/* Lee el comm del proceso actual desde /proc/self/comm */
static void get_comm(char *out, size_t len) {
    int fd = open("/proc/self/comm", O_RDONLY);
    if (fd < 0) { out[0] = '\0'; return; }
    ssize_t n = read(fd, out, len - 1);
    close(fd);
    if (n > 0) {
        out[n] = '\0';
        /* Quitar newline */
        char *nl = strchr(out, '\n');
        if (nl) *nl = '\0';
    } else {
        out[0] = '\0';
    }
}

/* Sanitizar comm para nombre de archivo (igual que el daemon) */
static void sanitize(const char *in, char *out, size_t len) {
    size_t i;
    for (i = 0; i < len - 1 && in[i]; i++) {
        char c = in[i];
        out[i] = (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
                 (c >= '0' && c <= '9') || c == '-' || c == '_'
                 ? c : '_';
    }
    out[i] = '\0';
}

/* Lee use_gpu del score file del daemon */
static int should_use_gpu(const char *comm) {
    char safe[MAX_COMM];
    char path[MAX_PATH];
    char buf[MAX_CONTENT];
    int fd, n, result = 0;

    sanitize(comm, safe, sizeof(safe));
    snprintf(path, sizeof(path), "%s/%s", SCORES_DIR, safe);

    fd = open(path, O_RDONLY);
    if (fd < 0) return 0;

    n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n <= 0) return 0;
    buf[n] = '\0';

    /* Buscar "use_gpu=1" en el contenido */
    char *line = buf;
    while (line && *line) {
        if (strncmp(line, "use_gpu=", 8) == 0) {
            result = (line[8] == '1');
            break;
        }
        line = strchr(line, '\n');
        if (line) line++;
    }
    return result;
}

/* Constructor: se ejecuta ANTES de main() y antes de que libGL se inicialice */
__attribute__((constructor(101)))
static void tgd_gpu_init(void) {
    char comm[MAX_COMM];

    /* No actuar si ya está seteado (evitar re-entrancia) */
    if (getenv("NTVIDIA_CHECKED")) return;
    setenv("NTVIDIA_CHECKED", "1", 1);

    /* No actuar sobre procesos del propio daemon o root críticos */
    get_comm(comm, sizeof(comm));
    if (!comm[0]) return;
    if (strcmp(comm, "tgd-gpu") == 0) return;
    if (strcmp(comm, "sudo") == 0) return;
    if (strcmp(comm, "su") == 0) return;

    /* Si el daemon no está corriendo (directorio ausente), no hacer nada */
    struct stat st;
    if (stat(SCORES_DIR, &st) < 0) return;

    /* Leer decisión */
    if (should_use_gpu(comm)) {
        setenv("__NV_PRIME_RENDER_OFFLOAD",    "1",      1);
        setenv("__NV_PRIME_RENDER_OFFLOAD_PROVIDER", "NVIDIA-G0", 1);
        setenv("__GLX_VENDOR_LIBRARY_NAME",    "nvidia", 1);
        setenv("__EGL_VENDOR_LIBRARY_FILENAMES",
               "/usr/share/glvnd/egl_vendor.d/10_nvidia.json", 1);
        /* Log silencioso (solo si NTVIDIA_DEBUG=1) */
        if (getenv("NTVIDIA_DEBUG")) {
            fprintf(stderr, "[ntvidia] %s → RTX (PRIME activado)\n", comm);
        }
    } else {
        if (getenv("NTVIDIA_DEBUG")) {
            fprintf(stderr, "[ntvidia] %s → Intel\n", comm);
        }
    }
}
