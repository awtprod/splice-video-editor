"""Regenerate synthetic one-stream SDK fixtures with a full FFmpeg CLI."""
from pathlib import Path
import subprocess
import tempfile
import zipfile


def generate(folder):
    def media(name, source, *args):
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i", source,
                        *args, "-fflags", "+bitexact", str(folder / name)], check=True, timeout=30)

    def video(name, codec, *options, size="64x64", rate="25", frames="3"):
        media(name, f"color=s={size}:r={rate}", "-frames:v", frames, "-c:v", codec,
              "-threads", "1", *options)

    video("mpeg2video.mpg", "mpeg2video", "-f", "mpeg")
    video("h264.mpg", "libx264", "-f", "mpeg")
    video("mpeg2video.vob", "mpeg2video", "-target", "ntsc-dvd", size="720x480", rate="30000/1001")
    for name, fmt, size, rate in [("dvvideo.dv", "yuv411p", "720x480", "30000/1001"),
                                  ("dvvideo-50.dv", "yuv422p", "720x576", "25"),
                                  ("dvvideo-hd.dv", "yuv422p", "960x720", "50")]:
        video(name, "dvvideo", "-pix_fmt", fmt, size=size, rate=rate, frames="1")
    for codec in ["v210", "r210", "v410", "cfhd", "qtrle"]:
        video(codec + ".mov", codec)
    video("jpeg2000.mxf", "jpeg2000", size="256x128")
    video("mpeg4.m4v", "mpeg4")
    video("mpeg2video.m2v", "mpeg2video")
    video("h264.h264", "libx264")
    video("hevc.hevc", "libx265", "-x265-params", "pools=none:frame-threads=1:log-level=error")
    video("vp8.webm", "libvpx")
    for name, codec in [("mp2.ts", "mp2"), ("wavpack.wv", "wavpack"),
                        ("ac3.ac3", "ac3"), ("eac3.eac3", "eac3"), ("vorbis.ogg", "libvorbis"),
                        ("pcm_s16le.w64", "pcm_s16le"), ("pcm_s16be.caf", "pcm_s16be"),
                        ("pcm_s16be.aiff", "pcm_s16be"), ("pcm_s16le.mxf", "pcm_s16le")]:
        args = ["-f", "mxf_opatom"] if name.endswith(".mxf") else []
        media(name, "sine=frequency=300:sample_rate=48000:duration=0.12", "-c:a", codec, *args)
    srt = folder / "subrip.srt"
    srt.write_text("1\n00:00:01,000 --> 00:00:02,000\nSplice\n", encoding="ascii")
    for name, codec in [("mov_text.mp4", "mov_text"), ("webvtt.vtt", "webvtt")]:
        subprocess.run(["ffmpeg", "-v", "error", "-i", srt, "-c:s", codec, folder/name], check=True, timeout=30)

    scc = folder / "caption.scc"
    scc.write_text("Scenarist_SCC V1.0\n\n00:00:01:00\t9420 9420 94ae 94ae c849 942f 942f\n"
                   "\n00:00:02:00\t942c 942c\n", encoding="ascii")
    subprocess.run(["ffmpeg", "-v", "error", "-i", scc, "-c:s", "copy", folder/"eia_608.mov"],
                   check=True, timeout=30)
    scc.unlink()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        generate(folder)
        with zipfile.ZipFile(Path(__file__).with_name("fixtures.zip"), "w") as archive:
            for f in sorted(folder.iterdir()):
                archive.writestr(zipfile.ZipInfo(f.name), f.read_bytes(), zipfile.ZIP_DEFLATED)
