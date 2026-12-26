#!/bin/sh
# Runs several shot.py scenarios at once, each with its own copy of BQX_HOME.
#   scripts/shots.sh OUT_DIR SEED_HOME < scenarios    (one per line: NAME|STEP|STEP…)
out=$1; seed=$2; here=$(dirname "$0"); py=${PY:-python3}
while IFS= read -r line; do
  [ -z "$line" ] && continue
  name=${line%%|*}; rest=${line#*|}
  (
    home="$out/home-$name"; rm -rf "$home"; mkdir -p "$home"
    [ -d "$seed" ] && cp -R "$seed/." "$home/"
    IFS='|'; set -f; set -- $rest
    BQX_HOME="$home" "$py" "$here/shot.py" "$out" "$@" 2>&1 | sed "s/^/[$name] /"
  ) &
done
wait
