#!/bin/sh
# Hold the plain log of an apply to its last line: exit 0 where the run
# ended `run succeeded: no changes`, and 1 with the line it ended on where
# it ended any other way. A second apply of a description that holds is
# such a run.
#
#   sh ended-unchanged.sh <log>
set -eu

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <log>: the plain log of an apply, as \`lusid --no-tui\` writes it on stderr" >&2
  exit 2
fi

last=$(tail -n 1 "$1")
if [ "$last" = "run succeeded: no changes" ]; then
  exit 0
fi

echo "$0: the second apply changed something, or did not succeed. Its log, $1, ends:" >&2
echo "$last" >&2
exit 1
