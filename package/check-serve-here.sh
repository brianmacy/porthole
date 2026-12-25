#!/bin/bash
# Check whether programs could serve a viewer without a tailnet, as the benchmark does with the feature serve-here of the daemon.
# Nothing that is released may, nor may it have the clipboard that tests pretend, the feature pretend of mac-sys. Cargo turns the feature on for every program that it builds together with `bench`. Usage:
#   check-serve-here.sh without PROGRAM...   none could
#   check-serve-here.sh with PROGRAM...      each could, to see that this check still works
set -euo pipefail
MODE=${1:?with or without}
shift
[[ $MODE == with || $MODE == without ]] || { echo "with or without, not $MODE" >&2; exit 1; }
(($# > 0)) || { echo "which programs?" >&2; exit 1; }
for program in "$@"; do
    [[ -f $program ]] || { echo "there is no $program" >&2; exit 1; }
    # What rdd says instead of running.
    has=without
    ! grep -q "built with serve-here" "$program" || has=with
    if [[ $MODE == without ]] && grep -q "__CFPasteboardStartInProcessServer" "$program"; then
        echo "$program has the clipboard for tests" >&2
        exit 1
    fi
    [[ $has == "$MODE" ]] || { echo "$program is $has serve-here, not $MODE" >&2; exit 1; }
    echo "$program: $MODE serve-here"
done
