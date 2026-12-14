#!/bin/bash
# The release check for an OpenAI-compatible model server (written for `mylodon serve`): run on every Mylodon or
# Emptyhand release, and post the table in both repos.
#   1. what Emptyhand sees: the server's kind and its context window (`emptyhand models`)
#   2. the tool-use suite (`emptyhand eval`)
#   3. an MCP task, 3 runs each in bash mode, --mcp-native (hybrid) and --tools-only: add two notes, report the count
# Usage: tools/compare/model_server_check.sh API_BASE MODEL
# Env: EMPTYHAND (default emptyhand), RUNS (3), SKIP_SUITE (1: the MCP task only), MODES (bash mcp-native tools-only), ROWS (append outcome-labelled
# training rows of the MCP-task sessions to this file)
set -u
API_BASE=$1; MODEL=$2; EMPTYHAND=${EMPTYHAND:-emptyhand}; RUNS=${RUNS:-3}
HERE=$(cd "$(dirname "$0")" && pwd)
PY=$(command -v python3 || command -v python)
export OPENAI_API_KEY=${OPENAI_API_KEY:-none}
echo "== 1. what Emptyhand sees"
"$EMPTYHAND" models --api-base "$API_BASE"
if [ -z "${SKIP_SUITE:-}" ]; then
  echo "== 2. the tool-use suite"
  "$EMPTYHAND" eval --provider openai-chat --api-base "$API_BASE" --model "$MODEL"
fi
echo "== 3. an MCP task (two notes, then the count)"
PROMPT="Using the notes MCP server, add a note saying alpha and a note saying beta, then tell me how many notes there are."
for mode in ${MODES:-bash mcp-native tools-only}; do
  for i in $(seq 1 "$RUNS"); do
    R=$(mktemp -d); mkdir -p "$R/home" "$R/work"
    export EMPTYHAND_HOME="$R/home"
    "$EMPTYHAND" mcp add notes --env "NOTES_LOG=$R/calls.jsonl" --env "NOTES_FILE=$R/notes.json" -- "$PY" "$HERE/fake_notes_mcp.py" >/dev/null
    # Every mode names itself: since 0.4 a session with MCP servers is hybrid unless told otherwise.
    case $mode in bash) flag=(--no-mcp-native);; mcp-native) flag=(--mcp-native);; tools-only) flag=(--tools-only);; esac
    t0=$(date +%s)
    (cd "$R/work" && timeout 300 "$EMPTYHAND" --provider openai-chat --api-base "$API_BASE" --model "$MODEL" "${flag[@]}" \
        -p "$PROMPT" > "$R/reply.txt" 2> "$R/activity.txt"); code=$?
    adds=$(grep -c '"add_note"' "$R/calls.jsonl" 2>/dev/null || true)
    # A pass needs the notebook itself to hold the two notes (not just add_note calls) and the reply to say 2: a reply
    # that contradicts what the tools returned can't pass.
    held=$("$PY" -c "import json,sys; print(len(json.load(open(sys.argv[1]))))" "$R/notes.json" 2>/dev/null || echo 0)
    v=FAIL; [ "$held" -eq 2 ] && grep -qw 2 "$R/reply.txt" && v=PASS
    # ROWS=FILE: mark the session with its verdict and append its training rows (meta.outcome says pass or fail)
    if [ -n "${ROWS:-}" ]; then
      sid=$(ls "$R/home/sessions" 2>/dev/null | head -1)
      if [ -n "$sid" ]; then
        "$EMPTYHAND" sessions mark "$sid" "$(echo $v | tr A-Z a-z)" --why "notes task, $mode mode" >/dev/null
        "$EMPTYHAND" trace export "$sid" -o "$R/rows.jsonl" >/dev/null 2>&1 && cat "$R/rows.jsonl" >> "$ROWS"
      fi
    fi
    echo -e "$mode\t$i\t$v\t$(( $(date +%s) - t0 ))s\texit $code\tadd_note calls ${adds:-0}\tnotebook holds $held"
  done
done
