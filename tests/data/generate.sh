#!/bin/sh
# Makes the test streams in this directory from FFmpeg's synthetic sources, and
# the CRC-32 of every frame as decoded by FFmpeg. The random streams come from the
# tests in src/*/random.rs instead, with VIDEO_TRACER_SAVE.
set -eu
cd "$(dirname "$0")"

checksums() { # file, decoder options
    file=$1
    shift
    ffmpeg -nostdin -v error -threads 1 -flags bitexact "$@" -i "$file" \
        -fps_mode passthrough -f rawvideo - | python3 -c '
import sys, zlib
size = int(sys.argv[1])
while frame := sys.stdin.buffer.read(size):
    print(f"{zlib.crc32(frame):08x}")
' "$(ffmpeg -nostdin -v error "$@" -i "$file" -frames:v 1 -f rawvideo - | wc -c)" >"$file.crc32"
}

mpeg() { # file, source, encoder options
    file=$1
    source=$2
    shift 2
    ffmpeg -nostdin -v error -y -f lavfi -i "$source" "$@" -threads 1 \
        -flags +bitexact -f "${FORMAT:-rawvideo}" "$file"
    checksums "$file" -idct "${IDCT:-simple}"
}

small=testsrc2=size=120x72:rate=25
mpeg frames.m2v "$small" -frames:v 13 -c:v mpeg2video -g 12 -bf 2 -q:v 6
mpeg interlaced.m2v "$small" -frames:v 7 -c:v mpeg2video -g 6 -bf 1 -q:v 5 \
    -flags +ildct+ilme -top 1 -alternate_scan 1 -intra_vlc 1
mpeg 422.m2v testsrc2=size=118x70:rate=25 -frames:v 5 -c:v mpeg2video \
    -pix_fmt yuv422p -g 6 -bf 1 -q:v 5
mpeg mpeg1.m1v "$small" -frames:v 7 -c:v mpeg1video -g 6 -bf 2 -q:v 6
mpeg frames.m4v "$small" -frames:v 13 -c:v mpeg4 -g 12 -bf 2 -q:v 6 -flags +mv4
mpeg interlaced.m4v "$small" -frames:v 7 -c:v mpeg4 -g 6 -bf 1 -q:v 5 \
    -flags +ildct+ilme -alternate_scan 1 -mpeg_quant 1
mpeg parts.m4v "$small" -frames:v 5 -c:v mpeg4 -q:v 8 -data_partitioning 1 -ps 300
turning="$small,rotate=a=t:oh=ih:ow=iw"
FORMAT=m4v IDCT=auto mpeg gmc.m4v "$turning" -frames:v 7 -c:v libxvid -gmc 1 \
    -g 6 -q:v 6 -flags +qpel+mv4
