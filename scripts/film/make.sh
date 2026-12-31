#!/bin/sh
# Makes a promo video again: scripts/film/make.sh receipt|tabs [OUT.mp4]
#
# The app is recorded by `src/app/e2e/film.rs` with made-up data, no network and no
# login. The page draws the recordings, HyperFrames turns it into a video. Needs
# node, ffmpeg, uv, the font FiraCode Nerd Font Mono (FONTS is its folder) and the
# sounds of the HyperFrames skill media-use (SFX is their folder).
# Everything on the screen is said in <film>/film.js.
set -eu
film=$1
root=$(cd "$(dirname "$0")/../.." && pwd)
src=$root/scripts/film
out=${2:-$root/docs/video/$film.mp4}
work=${WORK:-$root/target/film}/$film
fonts=${FONTS:-$HOME/Library/Fonts}
export HYPERFRAMES_NO_TELEMETRY=1 DO_NOT_TRACK=1
py="uv run -q --with numpy --with scipy --with soundfile --with pyloudnorm python"

mkdir -p "$work/assets/rec" "$work/assets/fonts" "$work/sfx"
cp "$src/$film/page.html" "$src/$film/page.py" "$src/$film/hits.py" "$root/docs/logo/mark-light.svg" "$work/"
cp "$src/$film/film.js" "$src/term.js" "$work/assets/"
cp "$fonts/FiraCodeNerdFontMono-Regular.ttf" "$fonts/FiraCodeNerdFontMono-Bold.ttf" "$work/assets/fonts/"
[ -f "$work/assets/gsap.min.js" ] || curl -fsSL https://cdn.jsdelivr.net/npm/gsap@3.15.0/dist/gsap.min.js -o "$work/assets/gsap.min.js"

(cd "$root" && FILM="$work/assets/rec" cargo test film_ -- --ignored)
cd "$work"
[ -f music.wav ] || $py "$src/music.py"
[ -f sfx/key1.wav ] || $py "$src/sfx.py"
$py "$src/mix.py"
python3 page.py
# Only index.html may be there: page.html would count as a second film.
mkdir -p site && cp -R index.html assets site/
npx -y hyperframes@0.10.85 render site --quality delivery -o "$work/full.mp4"
# Under the 10 MB that GitHub takes. A player shows the first frame before anybody presses
# play, so that one is a frame from second 5, where the title stands.
cover="[1:v]trim=end_frame=1[c];[0:v][c]overlay=enable='eq(n,0)':eof_action=repeat[v]"
two() { ffmpeg -v error -y -i full.mp4 -ss 5 -i full.mp4 -filter_complex "$cover" -map "[v]" -c:v libx264 -preset slow -b:v 610k -pix_fmt yuv420p "$@"; }
two -pass 1 -an -f null /dev/null
two -pass 2 -map 0:a -af volume=-0.5dB -c:a aac -b:a 128k -movflags +faststart "$out"
ls -l "$out"
