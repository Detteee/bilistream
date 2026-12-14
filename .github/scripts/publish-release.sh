#!/usr/bin/env bash
set -euo pipefail

root="release/${TAG:?}"
notes="release-notes/$TAG.md"
assets=("$root/bilistream_linux.tar.gz" "$root/bilistream_windows.zip" "$root/SHA256SUMS")
for file in "$notes" "${assets[@]}"; do
  if [[ ! -s "$file" ]]; then
    echo "Missing or empty release file $file" >&2
    exit 1
  fi
done

metadata=(--title "Bilistream $TAG" --notes-file "$notes")
if gh release view "$TAG" > /dev/null 2>&1; then
  gh release edit "$TAG" "${metadata[@]}"
  gh release upload "$TAG" "${assets[@]}" --clobber
else
  gh release create "$TAG" "${metadata[@]}" "${assets[@]}"
fi
