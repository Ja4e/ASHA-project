#!/bin/bash

infile=${1:-asha_chime.wav}
outfilepath=${infile%.*}
outfile=${outfilepath##*/}

ffmpeg -y -i "$infile" -ar:a 16000 -filter:a "volume=0.1,pan=1c|c0=c0" -acodec pcm_s16le -f s16le "${outfile}_left.s16le"
ffmpeg -y -i "$infile" -ar:a 16000 -filter:a "volume=0.1,pan=1c|c0=c1" -acodec pcm_s16le -f s16le "${outfile}_right.s16le"
