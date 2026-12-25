#!/bin/sh
# Print one named query or schema section, preserving its statement boundaries.
set -eu
if [ "$#" -ne 1 ]; then
    printf 'Usage: %s database/file.sql\n' "$0" >&2
    exit 2
fi
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
awk -v section="$1" '
    /^-- vmotter-query: / {
        active = substr($0, length("-- vmotter-query: ") + 1) == section
        if (active) found++
        next
    }
    active { print }
    END { if (found != 1) exit 1 }
' "$root/queries.sql"
