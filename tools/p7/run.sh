#!/bin/bash
# P7: one arm of the Harbor benchmark (Terminal-Bench, CPU-only tasks) through xAI's API.
#
#   XAI_KEY_FILE=/path/to/key RUNTIME=/path/to/emptyhand-runtime tools/p7/run.sh freehand|emptyhand JOB [harbor args...]
#
# A local model instead (an OpenAI-compatible server the task containers can reach):
#   PROVIDER=openai-chat API_BASE=http://192.168.80.1:11434/v1 MODEL=qwen3:8b KEY_ENV=OLLAMA_API_KEY \
#   XAI_KEY_FILE=<file holding any placeholder> RUNTIME=... tools/p7/run.sh ...
#
# Both arms: the same dataset and tasks, model, endpoint and flat prices (each adapter fixes the transport and prices
# the same way). Effort is both harnesses' frozen default, high: Harbor 0.28 refuses reasoning_effort from an adapter
# that does not declare it, and neither adapter does. The key is read from a file and passed as the agent's environment, never written into
# the repository. Extra args go to `harbor run` (e.g. -l 3, or -i TASK ...). AK_EXTRA adds settings for both arms'
# sessions, e.g. AK_EXTRA="--ak context_window=16384" (a hosted model's window, matched to a local run).
set -euo pipefail
arm=$1; job=$2; shift 2
here=$(cd "$(dirname "$0")/../.." && pwd)
HB=${HB:-/root/hb-venv/bin}
MODEL=${MODEL:-grok-4.7}
PROVIDER=${PROVIDER:-openai-responses}
API_BASE=${API_BASE:-https://api.x.ai/v1}
KEY_ENV=${KEY_ENV:-XAI_API_KEY}
case $arm in
    freehand) agent=freehand.integrations.harbor:FreehandAgent; extra=() ;;
    emptyhand) agent=emptyhand_harbor:EmptyhandAgent; extra=(--ak "runtime=${RUNTIME:?set RUNTIME}") ;;
    *) echo "arm: freehand or emptyhand" >&2; exit 2 ;;
esac
export PYTHONPATH="$here/integrations/harbor${PYTHONPATH:+:$PYTHONPATH}"
exec "$HB/harbor" run -d terminal-bench/terminal-bench-cpu-only -a "$agent" -m "$MODEL" \
    --ak "provider=$PROVIDER" --ak "api_base=$API_BASE" --ak "api_key_env=$KEY_ENV" \
    --ae "$KEY_ENV=$(cat "${XAI_KEY_FILE:?set XAI_KEY_FILE}")" "${extra[@]}" ${AK_EXTRA:-} \
    -n "${CONCURRENCY:-1}" -o "${JOBS:-/root/p7-jobs}" --job-name "$job" "$@"
