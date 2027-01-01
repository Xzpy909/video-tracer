#!/bin/sh
# Makes the test streams in this directory from FFmpeg's synthetic sources, and
# the CRC-32 of every frame as decoded by FFmpeg. The random streams come from the
# tests in src/*/random.rs instead, with VIDEO_TRACER_SAVE.
set -eu
cd "$(dirname "$0")"

checksums() { # file, decoder options
    file=$1
    shift
    checksums_from "$file" "$@"
}

checksums_from() { # file for FFmpeg, decoder options
    source=$1
    shift
    ffmpeg -nostdin -v error -threads 1 -flags bitexact "$@" -i "$source" \
        -fps_mode passthrough ${PLANES:+-pix_fmt "$PLANES"} -f rawvideo - | python3 -c '
import sys, zlib
size = int(sys.argv[1])
while frame := sys.stdin.buffer.read(size):
    print(f"{zlib.crc32(frame):08x}")
' "$(ffmpeg -nostdin -v error "$@" -i "$source" -frames:v 1 \
        ${PLANES:+-pix_fmt "$PLANES"} -f rawvideo - | wc -c)" >"$file.crc32"
}

mpeg() { # file, source, encoder options
    file=$1
    source=$2
    shift 2
    ffmpeg -nostdin -v error -y -f lavfi -i "$source" "$@" -threads 1 \
        -flags +bitexact -f "${FORMAT:-rawvideo}" "$file"
    checksums "$file" -idct "${IDCT:-simple}"
}

prores() { # file, source, encoder options
    file=$1
    source=$2
    shift 2
    # FFmpeg does not read raw streams, so it gets another container.
    movie=$(mktemp -d)/movie.mov
    ffmpeg -nostdin -v error -y -f lavfi -i "$source" "$@" -threads 1 \
        -flags +bitexact "$movie"
    ffmpeg -nostdin -v error -y -i "$movie" -c copy -f rawvideo "$file"
    checksums_from "$movie"
    rm -r "$(dirname "$movie")"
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
prores 422.prores testsrc2=size=118x70:rate=25 -frames:v 2 -c:v prores_ks -profile:v 2
prores interlaced.prores "$small" -frames:v 2 -c:v prores_ks -profile:v 0 \
    -flags +ildct -top 0
prores 4444.prores "$small:alpha=128,format=yuva444p10" -frames:v 2 -c:v prores_ks \
    -profile:v 4 -alpha_bits 16
mpeg frames.mjpeg "$small" -frames:v 3 -c:v mjpeg -pix_fmt yuvj420p -q:v 4 -huffman optimal
mpeg frames.dnxhr testsrc2=size=258x130:rate=25 -frames:v 2 -c:v dnxhd -profile:v dnxhr_sq \
    -pix_fmt yuv422p
FORMAT=dv IDCT=auto mpeg 525.dv testsrc2=size=720x480:rate=30000/1001 -frames:v 1 -c:v dvvideo \
    -pix_fmt yuv411p
FORMAT=dv IDCT=auto mpeg 625.dv testsrc2=size=720x576:rate=25 -frames:v 1 -c:v dvvideo \
    -pix_fmt yuv420p
FORMAT=dv IDCT=auto mpeg 720p.dv testsrc2=size=960x720:rate=60000/1001 -frames:v 1 \
    -c:v dvvideo -pix_fmt yuv422p
# FFV1 has no raw streams.
FORMAT=avi mpeg frames.ffv1.avi "$small" -frames:v 7 -c:v ffv1 -level 3 -g 6 -slices 4 \
    -slicecrc 1 -coder range_tab -context 1 -pix_fmt yuv420p10
mpeg frames.h263 testsrc2=size=176x144:rate=25 -frames:v 7 -c:v h263 -g 6 -q:v 8 -flags +mv4
mpeg tools.h263 "$small" -frames:v 7 -c:v h263p -g 6 -q:v 8 -flags +mv4+aic+loop -umv 1 \
    -structured_slices 1 -ps 300
# These have no raw streams either.
FORMAT=avi mpeg frames.msmpeg4v2.avi "$small" -frames:v 7 -c:v msmpeg4v2 -g 6 -q:v 6
FORMAT=avi mpeg frames.msmpeg4.avi "$small" -frames:v 7 -c:v msmpeg4 -g 6 -q:v 6
FORMAT=avi mpeg frames.wmv1.avi "$small" -frames:v 7 -c:v wmv1 -g 6 -q:v 6
FORMAT=avi mpeg frames.wmv2.avi "$small" -frames:v 7 -c:v wmv2 -g 6 -q:v 6 -flags +loop
FORMAT=avi mpeg frames.spark.avi "$small" -frames:v 7 -c:v flv -g 6 -q:v 3 -flags +mv4
FORMAT=avi mpeg frames.huffyuv.avi "$small" -frames:v 1 -c:v huffyuv -pred median \
    -pix_fmt yuv422p
FORMAT=avi mpeg frames.utvideo.avi "$small" -frames:v 2 -c:v utvideo -pred median -slices 3 \
    -pix_fmt yuv420p
FORMAT=avi mpeg frames.magicyuv.avi "$small" -frames:v 1 -c:v magicyuv -pred median -slices 2 \
    -pix_fmt yuv420p
FORMAT=avi mpeg frames.cineform.avi testsrc2=size=128x72:rate=25 -frames:v 1 -c:v cfhd -quality low \
    -pix_fmt yuv422p10le
FORMAT=avi mpeg frames.svq1.avi "$small" -frames:v 4 -c:v svq1 -g 3
# Here the planes are green, blue and red.
FORMAT=avi PLANES=gbrp mpeg frames.cinepak.avi "$small" -frames:v 4 -c:v cinepak -g 3
FORMAT=avi mpeg frames.theora.avi testsrc2=size=118x70:rate=25 -frames:v 7 -c:v libtheora -g 6 \
    -q:v 6
