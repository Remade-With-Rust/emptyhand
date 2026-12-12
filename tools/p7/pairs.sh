#!/bin/bash
# P7 overnight: N tasks drawn with a fixed seed from Terminal-Bench's CPU-only set, each run by both harnesses,
# the leading harness alternating task by task (machine or model-server drift cannot favour one). One Harbor job
# per (harness, task): jobs named p7-<harness>-<task>. Same settings as tools/p7/run.sh (export PROVIDER, API_BASE,
# MODEL, KEY_ENV, XAI_KEY_FILE, RUNTIME first). Re-running skips jobs that already have a result.
#
#   tools/p7/pairs.sh TASKLIST N SEED      (TASKLIST: one task name per line)
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
list=$1; n=${2:-20}; seed=${3:-7}
mapfile -t tasks < <(python3 -c "import random,sys; t=sorted(l.strip() for l in open(sys.argv[1]) if l.strip()); print('\n'.join(random.Random(int(sys.argv[3])).sample(t, int(sys.argv[2]))))" "$list" "$n" "$seed")
echo "tasks (seed $seed): ${tasks[*]}"
i=0
for t in "${tasks[@]}"; do
    if (( i % 2 == 0 )); then arms=(freehand emptyhand); else arms=(emptyhand freehand); fi
    ran=0
    for arm in "${arms[@]}"; do
        job="p7-$arm-$t"
        if ls "${JOBS:-/root/p7-jobs}/$job"/*/result.json >/dev/null 2>&1; then echo "skip $job (done)"; continue; fi
        rm -rf "${JOBS:-/root/p7-jobs}/$job"   # a failed attempt's empty job dir
        for w in $(seq 1 60); do docker info >/dev/null 2>&1 && break; echo "waiting for docker"; sleep 10; done
        echo "$(date -u +%H:%M) start $job"; ran=1
        bash "$here/run.sh" "$arm" "$job" -i "${PREFIX-terminal-bench/}$t" -q > "/tmp/$job.log" 2>&1
        # Harbor can exit 0 without running anything (a filter matching no task): a job counts only with a result
        if ls "${JOBS:-/root/p7-jobs}/$job"/*/result.json >/dev/null 2>&1; then
            echo "$(date -u +%H:%M) end $job"
        else
            echo "$(date -u +%H:%M) FAILED $job (no trial result): $(tail -3 /tmp/$job.log | tr '\n' ' ' | cut -c1-200)"
        fi
    done
    # PRUNE_IMAGES=1: drop the task's Terminal-Bench images once both arms are done (each task pulls 1-6 GB;
    # without this a 10-task run grows WSL's disk by ~20 GB). Only after a task that ran, and in the background
    # with a time limit: a slow layer delete under load once held the loop for minutes.
    if [[ ${PRUNE_IMAGES:-0} == 1 && $ran == 1 ]]; then
        (docker images --format '{{.ID}} {{.Repository}}' | awk '$2=="harborframework/terminal-bench"{print $1}' \
            | sort -u | xargs -r timeout 600 docker rmi -f >/dev/null 2>&1 &)
    fi
    i=$((i + 1))
done
echo "all done $(date -u +%H:%M)"
