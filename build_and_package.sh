#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

PLUGIN_DIR="$SCRIPT_DIR/plugin/com.nicebrotherlol.spotiplay.sdPlugin"
mkdir -p "$PLUGIN_DIR/models"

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
