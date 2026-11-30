#!/usr/bin/env bash
# Run in an empty build directory (see README).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
platform=${1:?expected linux or windows}
work=$PWD
out=$work/sdk
src=$out/source
deps=$work/deps
jobs=${JOBS:-$(nproc)}
export SOURCE_DATE_EPOCH=1704067200 LC_ALL=C TZ=UTC
mkdir "$out"
mkdir -p "$src" "$deps/lib" "$deps/include" "$out/notices"
cp "$here"/{build.sh,sources.lock,README.md,action.yml,THIRD-PARTY-NOTICES.md,windows-time.patch} "$src/"
cp "$here/THIRD-PARTY-NOTICES.md" "$out/"
while read -r target name hash url; do
    [[ $target == all || $target == "$platform" ]] || continue
    if [[ -f "$here/$name" ]]; then
        cp "$here/$name" "$src/$name"
    else
        curl --fail --location --silent --show-error --retry 3 --max-time 180 -o "$src/$name" "$url"
    fi
    echo "$hash  $src/$name" | sha256sum -c -
done < "$here/sources.lock"
gpg --batch --dearmor -o release.gpg "$src/ffmpeg-devel.asc"
gpgv --keyring "$work/release.gpg" "$src/ffmpeg-8.1.3.tar.xz.asc" "$src/ffmpeg-8.1.3.tar.xz"
for name in ffmpeg-8.1.3.tar.xz zlib-1.4.tar.xz dav1d-1.5.3.tar.xz nv-headers.tar.gz; do
    tar xf "$src/$name"
done
prefix=$deps
platform_flags=()
case "$platform" in
linux)
    apt-get install -y --no-install-recommends "$src/libva-dev.deb" "$src/libdrm-dev.deb"
    cp /usr/share/doc/libva-dev/copyright "$out/notices/libva.txt"
    cp /usr/share/doc/libdrm-dev/copyright "$out/notices/libdrm.txt"
    platform_flags+=(--enable-vaapi --enable-libdrm --enable-encoder=h264_vaapi,hevc_vaapi,av1_vaapi)
    backends=(vaapi nvdec)
    ;;
windows)
    patch --directory=ffmpeg-8.1.3 -p1 < "$here/windows-time.patch"
    prefix=$(cygpath -m "$deps")
    tar xf "$src/amf.pkg.tar.zst"
    cp -r ucrt64/include/AMF "$deps/include/"
    cp ucrt64/share/licenses/amf-headers/LICENSE "$out/notices/amf.txt"
    platform_flags+=(--enable-w32threads --disable-pthreads --enable-d3d11va --enable-d3d12va --enable-dxva2 --enable-amf --enable-mediafoundation
        --enable-encoder=h264_amf,hevc_amf,av1_amf,h264_mf,hevc_mf,av1_mf)
    backends=(d3d11va d3d12va dxva2 nvdec)
    ;;
*) exit 2 ;;
esac
# Only static dependency archives go into deps/lib. FFmpeg itself stays shared.
cmake -S zlib-1.4 -B zbuild -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_POSITION_INDEPENDENT_CODE=ON
cmake --build zbuild --target zlibstatic
cp zbuild/*z*.a "$deps/lib/libz.a"
cp zlib-1.4/zlib.h zbuild/zconf.h "$deps/include/"
cp zlib-1.4/LICENSE "$out/notices/zlib.txt"
meson setup dbuild dav1d-1.5.3 --prefix="$prefix" --libdir=lib --default-library=static --buildtype=release \
    -Denable_tools=false -Denable_tests=false
ninja -C dbuild install
cp dav1d-1.5.3/COPYING "$out/notices/dav1d.txt"
make -C nv-codec-headers-n13.0.19.0 install PREFIX="$deps"
cp "$deps/include/ffnvcodec/"*.h "$out/notices/"
export PKG_CONFIG_PATH="$deps/lib/pkgconfig"
cd ffmpeg-8.1.3
pcm() {
    sed -nE "s/^extern const FFCodec ff_(pcm_[a-z0-9_]+)_${1};/\1/p" libavcodec/allcodecs.c | grep -v '_at$' | paste -sd,
}
flags=(--prefix=/splice --enable-shared --disable-static --disable-programs --disable-doc --disable-debug
    --disable-autodetect --disable-network --disable-avdevice --disable-avfilter --disable-everything
    --enable-swscale --enable-swresample --enable-protocol=file
    --enable-demuxer=mov,mxf,mpegts,mpegps,matroska,avi,wav,aiff,flac,mp3,aac,ogg,image2,yuv4mpegpipe,image_png_pipe,image_jpeg_pipe,image_tiff_pipe,image_dpx_pipe,image_exr_pipe
    --enable-bsf=extract_extradata
    --enable-parser=h264,hevc,av1,vp9,mpegvideo,mjpeg,png,dpx,prores,prores_raw,ffv1,dnxhd,aac,aac_latm,ac3,mpegaudio,flac,opus
    --enable-decoder="prores,prores_raw,dnxhd,h264,hevc,av1,libdav1d,vp9,mpeg2video,mjpeg,png,tiff,exr,dpx,rawvideo,ffv1,aac,aac_latm,mp3,mp3float,flac,alac,ac3,eac3,opus,$(pcm decoder)"
    --enable-encoder="prores_ks,dnxhd,png,tiff,dpx,exr,aac,h264_nvenc,hevc_nvenc,av1_nvenc,$(pcm encoder)"
    --enable-muxer=mov,mp4,mxf,wav,image2 --enable-zlib --enable-libdav1d --enable-ffnvcodec --enable-nvdec --enable-nvenc
    --pkg-config-flags=--static --extra-cflags="-I$prefix/include" --extra-ldflags="-L$prefix/lib")
for backend in "${backends[@]}"; do
    flags+=("--enable-hwaccel=h264_$backend,hevc_$backend,av1_$backend,vp9_$backend,mpeg2_$backend")
done
./configure "${flags[@]}" "${platform_flags[@]}" | tee configure-summary
if grep -E '^WARNING: (.*disabled|.*did not match)' configure-summary; then exit 1; fi
make -j"$jobs"
make install DESTDIR="$work/stage"
cp -a "$work/stage/splice/"{include,lib} "$out/"
if [[ $platform == windows ]]; then
    cp -a "$work/stage/splice/bin" "$out/"
    mv "$out"/bin/*.lib "$out/lib/"
    # A runner can load extra DLLs from MinGW on PATH that a player installation lacks.
    objdump -p "$out"/bin/*.dll | awk '/DLL Name:/ {print tolower($3)}' | tr -d '\r' | sort -u > "$out/windows-imports.txt"
    test -s "$out/windows-imports.txt"
    while read -r dll; do
        case "$dll" in
            api-ms-win-*.dll|kernel32.dll|ole32.dll|user32.dll|bcrypt.dll) continue ;;
        esac
        [[ -f "$out/bin/$dll" ]] || { echo "Unpackaged Windows import: $dll" >&2; exit 1; }
    done < "$out/windows-imports.txt"
    export PATH="$out/bin:$PATH"
else
    export LD_LIBRARY_PATH="$out/lib"
fi
make -j"$jobs" fate-cabac fate-golomb
cp COPYING.LGPLv2.1 "$out/"
{
    printf './configure'; printf ' %q' "${flags[@]}" "${platform_flags[@]}"; echo
    cat configure-summary "$here/sources.lock"
    gcc --version
    nasm -v
    meson --version
    cmake --version
    make --version
    echo "Enabled components"
    grep -E '^#define CONFIG_.* 1$' config_components.h
} > "$out/BUILD-INFO.txt"
