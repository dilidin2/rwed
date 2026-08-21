#!/usr/bin/env bash
# Recreate third_party/headers without sudo (apt-get download + dpkg -x).
# Needed by dependency builds: cpal → alsa headers, whisper.cpp → Vulkan
# headers + glslc (build-time shader compiler).
set -euo pipefail
PROJECT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
HDR="$PROJECT_DIR/third_party/headers"

mkdir -p "$HDR"
workdir=$(mktemp -d)
trap 'rm -rf "$workdir"' EXIT
cd "$workdir"

apt-get download libasound2-dev libvulkan-dev glslc libshaderc1
for d in *.deb; do
    dpkg -x "$d" "$HDR"
done

# SDK-style layout for FindVulkan (include/, lib/, bin/).
mkdir -p "$HDR/sdk"
ln -sfn ../usr/include "$HDR/sdk/include"
ln -sfn ../usr/lib/x86_64-linux-gnu "$HDR/sdk/lib"
ln -sfn ../usr/bin "$HDR/sdk/bin"
# The -dev deb ships only libvulkan.so -> libvulkan.so.1; the .so.1 itself
# comes from libvulkan1 (system). Link the system copy so the chain resolves.
ln -sfn /usr/lib/x86_64-linux-gnu/libvulkan.so.1 \
    "$HDR/usr/lib/x86_64-linux-gnu/libvulkan.so.1"
# Same for ALSA: the dev deb's libasound.so points at a .so.2.0.0 that
# lives in the runtime package (installed system-wide).
ln -sfn /usr/lib/x86_64-linux-gnu/libasound.so.2 \
    "$HDR/usr/lib/x86_64-linux-gnu/libasound.so"

# glslc needs libshaderc.so.1 from the extracted libshaderc1 package. It
# CANNOT rely on LD_LIBRARY_PATH: cargo overrides [env] values for build
# scripts, so the variable never survives to glslc (which is exec'd by a
# CMake custom command). Worse, whisper.cpp's vulkan-shaders-gen tool
# ignores glslc's exit code (waits, never checks status, prints
# "cannot compile <shader>" and returns), so a broken glslc silently
# produces truncated *.comp.cpp files that CMake then never regenerates.
# Make glslc self-contained with a wrapper instead.
GLSLC="$HDR/usr/bin/glslc"
if [ -x "$GLSLC" ] && [ ! -f "$GLSLC.real" ]; then
    mv "$GLSLC" "$GLSLC.real"
    cat > "$GLSLC" <<'WRAPPER'
#!/bin/sh
# glslc wrapper: glslc.real (from the `glslc` deb) needs libshaderc.so.1
# from the extracted libshaderc1 package, which is not on the system path.
# LD_LIBRARY_PATH is unreliable through cargo→build.rs→cmake→make, so it
# is baked in here (see scripts/fetch-headers.sh for details).
dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
export LD_LIBRARY_PATH="$dir/../lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$dir/glslc.real" "$@"
WRAPPER
    chmod +x "$GLSLC"
    echo "glslc wrapper installed."
fi

echo "OK: $HDR populated."
