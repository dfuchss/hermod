#!/usr/bin/env bash
# Takes the screenshots of the README and the wiki (docs/screenshots) from the demo app, with
# fictional data only: the UI test harness of scripts/ui-test.sh (headless WebKit, the demo
# app with the `ui-bridge` feature, no window on the screen) runs the specs in
# app/ui-tests/screenshots, which save every screen in the light and the dark theme. They are
# then scaled to 1600 px wide and recompressed with ImageMagick (`magick`), if it is installed.
#
# Arguments go to `playwright test` (e.g. `-g compose` for one screen).
set -euo pipefail
cd "$(dirname "$0")/.."

raw=app/ui-tests/output/docs-screenshots
rm -rf "$raw"
scripts/ui-test.sh --config playwright.screenshots.config.js "$@"

mkdir -p docs/screenshots
for file in "$raw"/*.png; do
    target="docs/screenshots/$(basename "$file")"
    if command -v magick >/dev/null; then
        magick "$file" -resize '1600x>' -strip -define png:compression-level=9 "$target"
    else
        cp "$file" "$target"
    fi
done
printf '\n==> %s\n' "screenshots in docs/screenshots"
