#!/usr/bin/env bash
# Builds the Linux release packages inside a Debian 12 (bookworm) container, as root, so the
# programs need glibc 2.36 at most (the FFmpeg SDK is built on the same release): Debian 12 and
# later, Ubuntu 23.04 and later.
#
#   docker run --rm -v "$PWD:/src" -v "$SDK:/sdk:ro" -v "$NOTICES:/notices:ro" -v "$OUT:/out" \
#       -v /etc/ssl/certs/ca-certificates.crt:/bootstrap-ca.pem:ro \
#       -e SPLICE_BUILD_COMMIT -e SPLICE_BUILD_DATE debian:bookworm-slim@sha256:... \
#       bash /src/native/packaging/linux/build-release.sh /sdk /notices/THIRD-PARTY-RUST.txt /out
#
# SDK is the Splice FFmpeg SDK (native/ffmpeg), THIRD-PARTY-RUST.txt cargo-about's notices
# (packaging/licenses). Writes the .deb and the tarball to OUT.
set -euo pipefail
sdk=$1 notices=$2 out=$3
native=$(cd "$(dirname "$0")/../.." && pwd)
export DEBIAN_FRONTEND=noninteractive

# The build tools come from the same dated Debian snapshot as the FFmpeg SDK's
# (native/ffmpeg/debian.sources), never from the moving archive: the same versions every time,
# checked by apt against the snapshot's signed indexes. The image itself is pinned by digest.
# The slim image has no CA bundle for https yet: the host's is mounted for apt alone.
cp "$native/ffmpeg/debian.sources" /etc/apt/sources.list.d/debian.sources
rm -f /etc/apt/sources.list
if [ -f /bootstrap-ca.pem ]; then
    export APT_CONFIG=/tmp/splice-apt.conf
    printf 'Acquire::https::CaInfo "/bootstrap-ca.pem";\n' > "$APT_CONFIG"
fi
# The compiler, bindgen's libclang, CMake for whisper.cpp (splice-speech), the ALSA headers cpal links against, the X11 and Wayland
# headers winit's build probes, the VA/DRM runtime the FFmpeg libraries were linked with, and
# the packaging tools (dpkg-deb, objdump, xz).
"$native/ci/apt_install.sh" --no-install-recommends ca-certificates curl build-essential clang libclang-dev \
    cmake pkg-config libasound2-dev libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxi-dev \
    libxrandr-dev libva2 libva-drm2 libdrm2 python3 xz-utils > /dev/null
mkdir -p "$out"
dpkg-query -W -f '${Package} ${Version} ${Architecture}\n' | sort > "$out/build-tools-linux.txt"
echo "build tools: $(wc -l < "$out/build-tools-linux.txt") Debian packages from $(sed -n 's|^URIs: ||p' "$native/ffmpeg/debian.sources" | head -1)"

# rustup, pinned by checksum, then exactly the toolchain in rust-toolchain.toml.
rustup_version=1.29.3
rustup_sha256=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55
curl -sSfL --retry 3 -o /tmp/rustup-init \
    "https://static.rust-lang.org/rustup/archive/$rustup_version/x86_64-unknown-linux-gnu/rustup-init"
echo "$rustup_sha256  /tmp/rustup-init" | sha256sum -c -
chmod +x /tmp/rustup-init
channel=$(sed -n 's/^channel = "\(.*\)"/\1/p' "$native/rust-toolchain.toml")
/tmp/rustup-init -y -q --profile minimal --default-toolchain "$channel" --no-modify-path
export PATH=$HOME/.cargo/bin:$PATH
rustc --version
test "$(rustc --version | cut -d' ' -f2)" = "$channel"

cd "$native"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$native/target} FFMPEG_DIR=$sdk CARGO_INCREMENTAL=0
# The programs find the FFmpeg libraries in lib/ beside them. No line tables (smaller packages;
# function names stay for backtraces).
export RUSTFLAGS='-C link-arg=-Wl,-rpath,$ORIGIN/lib' CARGO_PROFILE_RELEASE_DEBUG=0
cargo build --locked --release -p splice-app -p splice-cli -p splice-audio -p splice-aaf -p splice-interchange \
    -p splice-nleprojects -p splice-player -p splice-braw

stage=$(mktemp -d)/stage
python3 packaging/stage.py --platform linux --target-dir "$CARGO_TARGET_DIR" --ffmpeg "$sdk" \
    --rust-notices "$notices" --out "$stage"
packaging/linux/build-packages.sh "$stage" "$out"
ls -l "$out"
