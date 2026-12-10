#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

PLUGIN_DIR="$SCRIPT_DIR/plugin/com.nicebrotherlol.spotiplay.sdPlugin"
mkdir -p "$PLUGIN_DIR/models" "$PLUGIN_DIR/assets"

# 0. Regenerate plugin & state icons from Icon.png if Pillow (PIL) is available
if [[ -f "$SCRIPT_DIR/Icon.png" ]] && python3 -c "import PIL" &>/dev/null; then
  echo "==> Generating plugin icons from Icon.png..."
  python3 -c '
import os
from PIL import Image

src = Image.open("Icon.png").convert("RGBA")
assets_dir = "plugin/com.nicebrotherlol.spotiplay.sdPlugin/assets"

def make_padded(img, pad_ratio=0.08):
    w, h = img.size
    pad = int(max(w, h) * pad_ratio)
    canvas = Image.new("RGBA", (w + 2 * pad, h + 2 * pad), (0, 0, 0, 0))
    canvas.paste(img, (pad, pad), img)
    return canvas

def recolor_green(img, target_rgb):
    out = img.copy()
    px = out.load()
    w, h = out.size
    tr, tg, tb = target_rgb
    for y in range(h):
        for x in range(w):
            r, g, b, a = px[x, y]
            if a == 0:
                continue
            greenness = g - max(r, b)
            if greenness > 45 and g > 130:
                t = min(1.0, greenness / 130.0)
                px[x, y] = (int(r * (1 - t) + tr * t), int(g * (1 - t) + tg * t), int(b * (1 - t) + tb * t), a)
    return out

padded_idle = make_padded(src)
rec_src = make_padded(recolor_green(src, (230, 35, 45)))
search_src = make_padded(recolor_green(src, (245, 155, 35)))

src.resize((144, 144), Image.Resampling.LANCZOS).save(os.path.join(assets_dir, "icon.png"))
src.resize((288, 288), Image.Resampling.LANCZOS).save(os.path.join(assets_dir, "icon@2x.png"))
src.resize((28, 28), Image.Resampling.LANCZOS).save(os.path.join(assets_dir, "category.png"))
src.resize((56, 56), Image.Resampling.LANCZOS).save(os.path.join(assets_dir, "category@2x.png"))
padded_idle.resize((72, 72), Image.Resampling.LANCZOS).save(os.path.join(assets_dir, "action.png"))
padded_idle.resize((144, 144), Image.Resampling.LANCZOS).save(os.path.join(assets_dir, "action@2x.png"))
rec_src.resize((72, 72), Image.Resampling.LANCZOS).save(os.path.join(assets_dir, "recording.png"))
rec_src.resize((144, 144), Image.Resampling.LANCZOS).save(os.path.join(assets_dir, "recording@2x.png"))
search_src.resize((72, 72), Image.Resampling.LANCZOS).save(os.path.join(assets_dir, "searching.png"))
search_src.resize((144, 144), Image.Resampling.LANCZOS).save(os.path.join(assets_dir, "searching@2x.png"))
'
fi

# 1. Build static AVX2 whisper-cli if not already present (e.g. fresh git clone)
if [[ ! -x "$PLUGIN_DIR/whisper-cli" ]]; then
  echo "==> Building static whisper.cpp (whisper-cli)..."
  TMP_WHISPER="$(mktemp -d)"
  trap 'rm -rf "$TMP_WHISPER"' EXIT
  git clone --depth 1 https://github.com/ggml-org/whisper.cpp.git "$TMP_WHISPER/src"
  cmake -S "$TMP_WHISPER/src" -B "$TMP_WHISPER/build" \
    -DBUILD_SHARED_LIBS=OFF \
    -DCMAKE_BUILD_TYPE=Release \
    -DGGML_NATIVE=ON \
    -DWHISPER_BUILD_TESTS=OFF \
    -DWHISPER_BUILD_EXAMPLES=ON
  cmake --build "$TMP_WHISPER/build" --target whisper-cli -j "$(nproc)"
  strip "$TMP_WHISPER/build/bin/whisper-cli"
  cp "$TMP_WHISPER/build/bin/whisper-cli" "$PLUGIN_DIR/whisper-cli"
fi

# 2. Download default quantized multilingual Whisper small model if missing
MODEL_FILE="$PLUGIN_DIR/models/ggml-small-q5_1.bin"
if [[ ! -f "$MODEL_FILE" ]]; then
  echo "==> Downloading ggml-small-q5_1.bin..."
  curl -fSL -o "$MODEL_FILE" \
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small-q5_1.bin"
fi

# 3. Compile Rust OpenDeck plugin
echo "==> Building Spotiplay release binary..."
cargo build --release
cp "$SCRIPT_DIR/target/release/spotiplay-opendeck" "$PLUGIN_DIR/spotiplay-opendeck"
chmod +x "$PLUGIN_DIR/spotiplay-opendeck" "$PLUGIN_DIR/whisper-cli"

# 4. Package .streamDeckPlugin archive
OUT_PKG="$SCRIPT_DIR/com.nicebrotherlol.spotiplay.streamDeckPlugin"
rm -f "$OUT_PKG"

echo "==> Packaging $OUT_PKG..."
(
  cd "$SCRIPT_DIR/plugin"
  python3 -c '
import os, zipfile
out_path = "../com.nicebrotherlol.spotiplay.streamDeckPlugin"
with zipfile.ZipFile(out_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
    for root, _, files in os.walk("com.nicebrotherlol.spotiplay.sdPlugin"):
        for f in sorted(files):
            if f == "library_cache.json" or f.endswith(".part"):
                continue
            full = os.path.join(root, f)
            info = zipfile.ZipInfo(full)
            st = os.stat(full)
            info.external_attr = (st.st_mode & 0xFFFF) << 16
            info.compress_type = zipfile.ZIP_STORED if f.endswith(".bin") else zipfile.ZIP_DEFLATED
            with open(full, "rb") as fp:
                zf.writestr(info, fp.read())
print("Created", os.path.abspath(out_path))
'
)

echo "==> Done! Install com.nicebrotherlol.spotiplay.streamDeckPlugin in OpenDeck (Plugins -> Install from file)."
