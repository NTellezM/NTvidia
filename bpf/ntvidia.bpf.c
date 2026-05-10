// SPDX-License-Identifier: GPL-2.0
// NTvidia: BPF program - exec tracker
// Captura sched_process_exec y construye historial por binario

#include <vmlinux.h>
#include <bpf/bpf_helpers.h>
#include <bpf/bpf_tracing.h>
#include <bpf/bpf_core_read.h>

#define TASK_COMM_LEN 16
#define MAX_PATH_LEN  128
#define MAX_ENTRIES   512

// Evento enviado al daemon via ring buffer
struct exec_event {
    u32  pid;
    u32  tgid;
    u32  uid;
    char comm[TASK_COMM_LEN];
    char filename[MAX_PATH_LEN];
};

// Mapa: comm -> conteo de launches (para EMA en el daemon)
struct {
    __uint(type, BPF_MAP_TYPE_HASH);
    __uint(max_entries, MAX_ENTRIES);
    __type(key,   char[TASK_COMM_LEN]);
    __type(value, u64);
} launch_count SEC(".maps");

// Ring buffer -> daemon
struct {
    __uint(type, BPF_MAP_TYPE_RINGBUF);
    __uint(max_entries, 256 * 1024);
} exec_events SEC(".maps");

SEC("tracepoint/sched/sched_process_exec")
int ntvidia_exec(struct trace_event_raw_sched_process_exec *ctx)
{
    struct exec_event *e;
    struct task_struct *task;
    char comm[TASK_COMM_LEN];
    u64 *cnt, one = 1;

    // Reservar slot en ring buffer
    e = bpf_ringbuf_reserve(&exec_events, sizeof(*e), 0);
    if (!e) return 0;

    e->pid  = bpf_get_current_pid_tgid() & 0xFFFFFFFF;
    e->tgid = bpf_get_current_pid_tgid() >> 32;
    e->uid  = bpf_get_current_uid_gid() & 0xFFFFFFFF;
    bpf_get_current_comm(e->comm, sizeof(e->comm));

    // Intentar leer el filename del exec
    unsigned int fname_off = ctx->__data_loc_filename & 0xFFFF;
    bpf_probe_read_str(e->filename, sizeof(e->filename),
                       (void *)ctx + fname_off);

    bpf_ringbuf_submit(e, 0);

    // Actualizar conteo de launches por comm
    bpf_get_current_comm(comm, sizeof(comm));
    cnt = bpf_map_lookup_elem(&launch_count, comm);
    if (cnt) {
        __sync_fetch_and_add(cnt, 1);
    } else {
        bpf_map_update_elem(&launch_count, comm, &one, BPF_NOEXIST);
    }

    return 0;
}

char LICENSE[] SEC("license") = "GPL";
