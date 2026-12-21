#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
# Author: Emerson Busson
# Email: emersonbusson@gmail.com
# GitHub: https://github.com/emersonbusson
# LinkedIn: https://www.linkedin.com/in/emersonbusson
# Source: https://github.com/emersonbusson/vramshared
# File: scripts/package/test-render-release-notes.sh
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
SCRIPT="$ROOT/scripts/package/render-release-notes.sh"
TMP=$(mktemp -d)
trap 'rm -rf -- "$TMP"' EXIT

# 1. Legitimate curated CHANGELOG.md path
cat > "$TMP/CHANGELOG.md" <<'EOF'
# Changelog

## [1.0.6] - 2026-11-28

### Fixed

- Standardize automated release notes for every v1.0.x publication.

## [1.0.5] - 2026-11-27

### Added

- Previous entry.
EOF

bash "$SCRIPT" \
  --tag v1.0.6 \
  --repo emersonbusson/vramshared \
  --changelog "$TMP/CHANGELOG.md" \
  --previous-tag v1.0.5 \
  --out "$TMP/curated.md"

grep -Fq "# vRamShared v1.0.6" "$TMP/curated.md"
grep -Fq "## Fixed" "$TMP/curated.md"
grep -Fq "Standardize automated release notes" "$TMP/curated.md"
grep -Fq "https://raw.githubusercontent.com/emersonbusson/vramshared/v1.0.6/scripts/install.sh" "$TMP/curated.md"
grep -Fq "SHA256SUMS.txt" "$TMP/curated.md"
grep -Fq "https://github.com/emersonbusson/vramshared/compare/v1.0.5...v1.0.6" "$TMP/curated.md"
! grep -Fq "Previous entry." "$TMP/curated.md"
echo "PASS render-release-notes uses curated CHANGELOG.md section"

# 2. Legitimate fallback path from GitHub generated-notes payload
cat > "$TMP/generated.json" <<'EOF'
{
  "name": "v1.0.7",
  "body": "## What's Changed\n* feat(pooled-cache): add batched page readback by @emersonbusson in https://github.com/emersonbusson/vramshared/pull/40\n* fix(installer): verify staged digest before pivot by @emersonbusson in https://github.com/emersonbusson/vramshared/pull/41\n* ci: verify release-notes rendering by @emersonbusson in https://github.com/emersonbusson/vramshared/pull/42\n* chore(release): prepare RamShared 1.0.7 by @emersonbusson in https://github.com/emersonbusson/vramshared/pull/43\n\n**Full Changelog**: https://github.com/emersonbusson/vramshared/compare/v1.0.6...v1.0.7"
}
EOF

bash "$SCRIPT" \
  --tag v1.0.7 \
  --repo emersonbusson/vramshared \
  --changelog "$TMP/CHANGELOG.md" \
  --generated-notes-file "$TMP/generated.json" \
  --out "$TMP/fallback.md"

grep -Fq "# vRamShared v1.0.7" "$TMP/fallback.md"
grep -Fq "## Highlights" "$TMP/fallback.md"
grep -Fq "### Features" "$TMP/fallback.md"
grep -Fq "### Fixes" "$TMP/fallback.md"
grep -Fq "### Security, CI & Packaging" "$TMP/fallback.md"
grep -Fq "[#40](https://github.com/emersonbusson/vramshared/pull/40)" "$TMP/fallback.md"
grep -Fq "[#41](https://github.com/emersonbusson/vramshared/pull/41)" "$TMP/fallback.md"
test "$(grep -c '@emersonbusson' "$TMP/fallback.md")" = 1
test "$(tail -n1 "$TMP/fallback.md")" = '*Changes by @emersonbusson.*'
! grep -Fq "prepare RamShared 1.0.7" "$TMP/fallback.md"
grep -Fq "https://github.com/emersonbusson/vramshared/compare/v1.0.6...v1.0.7" "$TMP/fallback.md"
echo "PASS render-release-notes formats fallback generated notes cleanly"

# 3. Keep authorship accurate when a change has another or unknown author.
cat > "$TMP/mixed.md" <<'EOF'
## What's Changed
* fix(installer): keep prior evidence by @EmersonBusson in https://github.com/emersonbusson/vramshared/pull/50
* feat(monitor): show progress by @another-author in https://github.com/emersonbusson/vramshared/pull/51

## New Contributors
* @another-author made their first contribution in https://github.com/emersonbusson/vramshared/pull/51
EOF
bash "$SCRIPT" --tag v1.0.7 --repo emersonbusson/vramshared --generated-notes-file "$TMP/mixed.md" --out "$TMP/mixed-out.md"
grep -Fq 'Keep prior evidence by @EmersonBusson ([#50]' "$TMP/mixed-out.md"
grep -Fq 'Show progress by @another-author ([#51]' "$TMP/mixed-out.md"
! grep -Fq 'first contribution' "$TMP/mixed-out.md"
! grep -Fq 'Changes by @' "$TMP/mixed-out.md"
sed 's/ by @another-author//' "$TMP/mixed.md" > "$TMP/unknown.md"
bash "$SCRIPT" --tag v1.0.7 --repo emersonbusson/vramshared --generated-notes-file "$TMP/unknown.md" --out "$TMP/unknown-out.md"
! grep -Fq 'Changes by @' "$TMP/unknown-out.md"
grep -Fq 'Keep prior evidence by @EmersonBusson ([#50]' "$TMP/unknown-out.md"

# 4. Curated highlights use the same credit when release metadata is supplied.
bash "$SCRIPT" --tag v1.0.6 --repo emersonbusson/vramshared --changelog "$TMP/CHANGELOG.md" \
  --generated-notes-file "$TMP/generated.json" --out "$TMP/curated-credit.md"
grep -Fq 'Standardize automated release notes' "$TMP/curated-credit.md"
test "$(tail -n1 "$TMP/curated-credit.md")" = '*Changes by @emersonbusson.*'
echo 'PASS single, mixed, missing and curated release attribution'

mkdir "$TMP/bin"
cat > "$TMP/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ "$*" == "api repos/emersonbusson/vramshared/releases/generate-notes -f tag_name=v1.0.6 -f previous_tag_name=v1.0.5 -f target_commitish=$FIXTURE_COMMIT" ]]
if [[ ${FIXTURE_OFFLINE:-0} == 1 ]]; then exit 1; fi
cat "$FIXTURE_NOTES"
EOF
chmod 0755 "$TMP/bin/gh"
FIXTURE_COMMIT=1234567890123456789012345678901234567890
FIXTURE_NOTES="$TMP/generated.json" FIXTURE_COMMIT="$FIXTURE_COMMIT" PATH="$TMP/bin:$PATH" \
  bash "$SCRIPT" --tag v1.0.6 --repo emersonbusson/vramshared --changelog "$TMP/CHANGELOG.md" \
  --previous-tag v1.0.5 --target-commit "$FIXTURE_COMMIT" --out "$TMP/curated-target.md"
test "$(tail -n1 "$TMP/curated-target.md")" = '*Changes by @emersonbusson.*'

FIXTURE_OFFLINE=1 FIXTURE_COMMIT="$FIXTURE_COMMIT" PATH="$TMP/bin:$PATH" \
  bash "$SCRIPT" --tag v1.0.6 --repo emersonbusson/vramshared --changelog "$TMP/CHANGELOG.md" \
  --previous-tag v1.0.5 --target-commit "$FIXTURE_COMMIT" --out "$TMP/curated-offline.md" 2> "$TMP/curated-offline.log"
grep -Fq 'Standardize automated release notes' "$TMP/curated-offline.md"
grep -Fq 'release attribution metadata unavailable' "$TMP/curated-offline.log"
! grep -Fq 'Changes by @' "$TMP/curated-offline.md"

# 5. Refusal tests (#13): invalid tags, invalid repo, empty generated notes
for bad_tag in "v1.0.6-dirty" "1.0.6" "v0.14.1" "../v1.0.6"; do
  if bash "$SCRIPT" --tag "$bad_tag" --repo emersonbusson/vramshared --generated-notes-file "$TMP/generated.json" --out "$TMP/bad.md" 2>/dev/null; then
    echo "FAIL expected refusal for bad tag: $bad_tag" >&2
    exit 1
  fi
done
echo "PASS render-release-notes refuses invalid SemVer tags"

if bash "$SCRIPT" --tag v1.0.7 --repo "bad repo" --generated-notes-file "$TMP/generated.json" --out "$TMP/bad.md" 2>/dev/null; then
  echo "FAIL expected refusal for bad repo" >&2
  exit 1
fi
echo "PASS render-release-notes refuses invalid repository identifier"

printf '{"body": ""}\n' > "$TMP/empty.json"
if bash "$SCRIPT" --tag v1.0.8 --repo emersonbusson/vramshared --changelog "$TMP/CHANGELOG.md" --generated-notes-file "$TMP/empty.json" --out "$TMP/bad.md" 2>/dev/null; then
  echo "FAIL expected refusal for empty generated notes" >&2
  exit 1
fi
echo "PASS render-release-notes refuses empty release notes"

for bad_commit in "HEAD" "1234" "ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ" "../bad"; do
  if bash "$SCRIPT" --tag v1.0.6 --repo emersonbusson/vramshared --changelog "$TMP/CHANGELOG.md" --target-commit "$bad_commit" --out "$TMP/bad.md" 2>/dev/null; then
    echo "FAIL expected refusal for bad target commit: $bad_commit" >&2
    exit 1
  fi
done
echo "PASS render-release-notes refuses invalid target commit"
