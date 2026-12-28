#!/usr/bin/env bash
# Generate and check the Markdown versions and llms.txt of the built docs (KTC-146).
# Usage: bash scripts/llms-docs.sh [built-site-dir]
set -euo pipefail
site=${1:-docs/book}
scripts=$(dirname "$0")
base=https://docs.terraphim.ai
python3 -B -m unittest discover -s "$scripts" -p 'test_llms_md.py'
python3 -B "$scripts/llms_md.py" build "$site" --base-url "$base" \
  --title "Terraphim AI documentation" \
  --summary "Documentation for Terraphim AI, a privacy-first assistant built on knowledge graphs."
# print.html is md-book's concatenation of every chapter. It does not rebase their
# relative links, and each link is already checked on the chapter's own page.
python3 -B "$scripts/llms_md.py" check "$site" --base-url "$base" \
  --known-broken "$scripts/llms-known-broken.txt" \
  --aggregate-page print.html
