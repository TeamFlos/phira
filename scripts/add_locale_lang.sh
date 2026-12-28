#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

usage() {
    echo "Usage: $0 <lang-id> <lang-name>"
    echo "  lang-id:   BCP 47 language tag, e.g. es-ES"
    echo "  lang-name: Display name in that language, e.g. Español"
    exit 1
}

[[ $# -eq 2 ]] || usage

LANG_ID="$1"
LANG_NAME="$2"

# Validate format loosely
if ! [[ "$LANG_ID" =~ ^[a-z]{2,3}-[A-Z]{2,3}$ ]]; then
    echo "Error: lang-id should look like 'en-US' or 'zh-CN'" >&2
    exit 1
fi

# Create locale dirs and empty .ftl files
for base in prpr phira; do
    ref_dir="$REPO_ROOT/$base/locales/en-US"
    new_dir="$REPO_ROOT/$base/locales/$LANG_ID"

    if [[ -d "$new_dir" ]]; then
        echo "Warning: $new_dir already exists, skipping file creation"
    else
        mkdir -p "$new_dir"
        for ftl in "$ref_dir"/*.ftl; do
            touch "$new_dir/$(basename "$ftl")"
        done
        echo "Created $new_dir with $(ls "$new_dir" | wc -l) empty .ftl files"
    fi
done

# Insert into prpr-l10n/src/lib.rs in sorted order
LIB_RS="$REPO_ROOT/prpr-l10n/src/lib.rs"

# Check if already present
if grep -qF "\"$LANG_ID\"" "$LIB_RS"; then
    echo "Warning: $LANG_ID already exists in $LIB_RS, skipping"
    exit 0
fi

# Keep the picker in display order without sorting at runtime.
python3 - "$LIB_RS" "$LANG_ID" "$LANG_NAME" <<'PYEOF'
import json
import re
import sys
import unicodedata
from pathlib import Path


def sort_key(entry):
    tag, name = entry
    # Compare base letters, ignoring accents, spaces and punctuation.
    normalized = unicodedata.normalize("NFKD", name)
    letters = "".join(c for c in normalized if c.isalpha()).lower()
    return letters, name, tag


path = Path(sys.argv[1])
lang_id, lang_name = sys.argv[2:]
text = path.read_text(encoding="utf-8")
block = re.search(r'langs!\s*\{(.*?)^\}', text, re.MULTILINE | re.DOTALL)
if not block:
    sys.exit("Error: could not find langs! block in lib.rs")

entries = []
for line in block[1].strip().splitlines():
    match = re.fullmatch(r'\s*"([^"]+)":\s*(".*"),?\s*', line)
    if not match:
        sys.exit(f"Error: unexpected langs! entry: {line}")
    entries.append((match[1], json.loads(match[2])))
entries.append((lang_id, lang_name))

# The langs! macro requires commas between entries but not after the last.
body = ",\n".join(
    f'    "{tag}": {json.dumps(name, ensure_ascii=False)}'
    for tag, name in sorted(entries, key=sort_key)
)
path.write_text(text[:block.start(1)] + "\n" + body + "\n" + text[block.end(1):], encoding="utf-8")
print(f"Inserted {lang_id} into {path}")
PYEOF
