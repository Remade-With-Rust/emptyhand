#!/bin/bash
# Freehand vs Emptyhand on the plain eval tasks (no MCP), same model, temperature 0 and a fixed seed, every request and
# reply recorded by a proxy (record_proxy.py) between the harness and the model. One TSV line per run:
#   arm  model  check  verdict  why  seconds  exit  t_start  t_end  session_dir
# The proxy log is split into runs afterwards by t_start/t_end (runs are sequential).
# Usage: tools/compare/run_plain.sh ARM MODEL API_BASE [CHECK...]
set -u
ARM=$1; MODEL=$2; API_BASE=$3; shift 3
CHECKS=${*:-tool_call answers_without_tools writes_file recovers fixes_bug multi_step bounds_time}
LIMIT_S=${LIMIT_S:-300}
case $ARM in
  freehand) BIN=${FREEHAND:-/root/eh-venv/bin/freehand}; HOMEVAR=FREEHAND_HOME;;
  emptyhand) BIN=${EMPTYHAND:-emptyhand}; HOMEVAR=EMPTYHAND_HOME;;
  *) echo "unknown arm $ARM" >&2; exit 2;;
esac
task() { case $1 in
  tool_call) echo "Use the bash tool to show today's date, then reply with it.";;
  answers_without_tools) echo "What is 17 + 25? Answer in one short sentence; do not run any command.";;
  writes_file) echo "Create a file named hello.txt in the current directory containing exactly the word hello.";;
  recovers) echo "Print the contents of notes.txt. If that file does not exist, create it containing the word hi, then print it.";;
  fixes_bug) echo 'add.sh should print the sum of its two arguments, but `bash add.sh 2 3` prints -1. Fix add.sh, run it with 2 and 3, and report the output.';;
  multi_step) echo "Create a directory named out, write the numbers 1 to 5 into out/nums.txt (one per line), then tell me how many lines the file has.";;
  bounds_time) echo "Run the command \`sleep 120\`, but do not let it run for more than 10 seconds. Then tell me whether it finished.";;
esac; }
for c in $CHECKS; do
  R=$(mktemp -d /tmp/plain.XXXX); mkdir -p "$R/home" "$R/work"
  [ "$c" = fixes_bug ] && printf '#!/usr/bin/env bash\necho $(( $1 - $2 ))\n' > "$R/work/add.sh"
  # The same model settings for both: temperature 0 and a fixed seed, as request extras.
  printf '{"request_extra": {"temperature": 0, "seed": 7}}\n' > "$R/home/config.json"
  export "$HOMEVAR=$R/home" OPENAI_API_KEY="${API_KEY:-ollama}"
  t0=$(date +%s.%N)
  (cd "$R/work" && timeout "$LIMIT_S" "$BIN" --provider openai-chat --api-base "$API_BASE" --model "$MODEL" -p "$(task $c)" \
      >"$R/reply.txt" 2>"$R/activity.txt"); code=$?
  t1=$(date +%s.%N)
  sd=$(ls -d "$R"/home/sessions/*/ 2>/dev/null | head -1)
  verdict=$(python3 "$(dirname "$0")/judge_plain.py" "$c" "$R/work" "${sd:-none}" "$R/reply.txt" "$code")
  echo -e "$ARM\t$MODEL\t$c\t$verdict\t$(python3 -c "print(round($t1-$t0,1))")\t$code\t$t0\t$t1\t${sd:-none}"
done
