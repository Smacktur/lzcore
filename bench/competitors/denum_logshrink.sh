#!/usr/bin/env bash
# Denum and LogShrink on whole Loghub files. Tested on Ubuntu 24.04 x86-64.
#
# Usage: bash bench/competitors/denum_logshrink.sh DATA OUT.tsv [System ...]
#   DATA     directory with <System>/<System>.log (bench/fetch_loghub.sh)
#   OUT.tsv  appended: system, tool, mode, input bytes, archive bytes, seconds, peak RSS KB, check
#   WORK     build and scratch directory (default: $HOME/lzcore-competitors)
#
# System packages: build-essential git p7zip-full libpcre2-dev libboost-iostreams-dev time, and uv
# (https://docs.astral.sh/uv/) for the Python 3.10 environment of LogShrink.
#
# Build, done once by this script:
#   Denum at a3a6975 (Apache-2.0):
#     g++ -O3 -std=c++17 -include cstring -o denum_compress denum_compress.cpp -lboost_iostreams -lpthread -lpcre2-8
#     (-include cstring: the source calls strlen without including <cstring>)
#   LogShrink at 59ce494 (MIT):
#     python_compression/parser/LengthSearch.cpp: "return 0;" added at the end of LengthSearch::addTemplate,
#     which is declared int and returns nothing (gcc 13 at -O2 turns that into a trap); then make there.
#     Python 3.10 with pandas 1.4.2, numpy 1.22.4, scipy 1.7.3, scikit-learn 1.0.2, textdistance 4.2.1:
#     Python 3.9 shadows LogShrink's "parser" package with the standard module, newer numpy and pandas
#     lack np.long and pd.value_counts.
#
# Checks: Denum's decoder only handles Apache (its README), so Denum archives are not checked.
# LogShrink archives are decompressed with its decompress_run.py and compared with the input.
set -euo pipefail
DATA=$(cd "$1" && pwd); OUT=$2; shift 2
SYSTEMS=${*:-Android Apache BGL Hadoop HDFS HealthApp HPC Linux Mac OpenSSH OpenStack Proxifier Spark Zookeeper}
WORK=${WORK:-$HOME/lzcore-competitors}
DENUM_COMMIT=a3a697564e378643461e27ab92ea44b098424c35
LOGSHRINK_COMMIT=59ce49434eec06c709c7e16027a46214a6c37961
# header fields of each Loghub format, from LogShrink's exp_shell_scripts/run_logshrink.py
declare -A HL=([Android]=6 [Apache]=6 [BGL]=9 [Hadoop]=5 [HDFS]=5 [HealthApp]=3 [HPC]=6 [Linux]=5 [Mac]=5
  [OpenSSH]=5 [OpenStack]=7 [Proxifier]=4 [Spark]=4 [Zookeeper]=6)
W=$WORK/tmp
mkdir -p "$W"

checkout() {
  [ -d "$2/.git" ] || git clone -q "$1" "$2"
  git -C "$2" fetch -q origin "$3" 2>/dev/null || true
  git -C "$2" checkout -q "$3"
}

if [ ! -x "$WORK/Denum/denum_compress" ]; then
  checkout https://github.com/gaiusyu/Denum "$WORK/Denum" $DENUM_COMMIT
  (cd "$WORK/Denum" && g++ -O3 -std=c++17 -include cstring -o denum_compress denum_compress.cpp \
    -lboost_iostreams -lpthread -lpcre2-8)
fi
if [ ! -d "$WORK/ls310" ]; then
  checkout https://github.com/IntelligentDDS/LogShrink "$WORK/LogShrink" $LOGSHRINK_COMMIT
  python3 - "$WORK/LogShrink/python_compression/parser/LengthSearch.cpp" <<'EOF'
import sys
p = sys.argv[1]; s = open(p).read()
old = 'LengthTemplatePool[TemplateLength].push_back(tempnode);\n}'
if 'push_back(tempnode);\n    return 0;' not in s:
    assert old in s, 'LengthSearch.cpp changed, patch does not apply'
    s = s.replace(old, 'LengthTemplatePool[TemplateLength].push_back(tempnode);\n    return 0;\n}', 1)
    open(p, 'w').write(s)
EOF
  make -C "$WORK/LogShrink/python_compression/parser"
  uv venv -q -p 3.10 "$WORK/ls310"
  VIRTUAL_ENV=$WORK/ls310 uv pip install -q pandas==1.4.2 numpy==1.22.4 scipy==1.7.3 scikit-learn==1.0.2 \
    textdistance==4.2.1 tqdm python-Levenshtein
fi

peak() { grep "Maximum resident" "$1" | awk '{print $NF}'; }
secs() { grep "Elapsed (wall" "$1" | awk '{n=split($NF,a,":"); s=0; for(i=1;i<=n;i++) s=s*60+a[i]; print s}'; }

for s in $SYSTEMS; do
  f=$DATA/$s/$s.log
  f=$(realpath "$f")
  raw=$(stat -c %s "$f")

  # Denum: chunks of 100000 lines (the papers' setting) and one chunk for the whole file
  # (a chunk can not be larger than the file: Denum reserves the chunk's line count up front)
  for chunk in 100000 $(( $(wc -l < "$f") + 1 )); do
    cd "$WORK/Denum" && mkdir -p "Logs/$s" output && ln -sfn "$f" "Logs/$s/$s.log"
    /usr/bin/time -v ./denum_compress "$s" "$chunk" 1 > "$W/denum.out" 2> "$W/denum.time"
    size=$(cat output/"$s"/compressed*.xz 2>/dev/null | wc -c)
    printf "%s\tDenum\tchunk %s\t%s\t%s\t%s\t%s\tnot checked\n" "$s" "$chunk" "$raw" "$size" \
      "$(secs "$W/denum.time")" "$(peak "$W/denum.time")" >> "$OUT"
    rm -rf "output/$s"
  done

  # LogShrink with the configuration that its run_shell.sh leaves active; archive = the .7z files
  rm -rf "$W/ls_in" "$W/ls_out" "$W/ls_rest" && mkdir -p "$W/ls_in/$s" && ln -s "$f" "$W/ls_in/$s/$s.log"
  cd "$WORK/LogShrink/python_compression"
  PATH=$WORK/ls310/bin:$PATH /usr/bin/time -v python run.py -TN 8 -ds "$s" -E E -K lzma -wh 20 -th 4 -NC 16 \
    -mt 0.5 -C -P -V -S -I "$W/ls_in/" -outdir "$W/ls_out" -L "${HL[$s]}" > "$W/ls.out" 2> "$W/ls.time" || true
  size=$(cat "$W/ls_out/$s"/*.7z 2>/dev/null | wc -c)
  cs=$(secs "$W/ls.time"); cm=$(peak "$W/ls.time")
  (cd decompression && PATH=$WORK/ls310/bin:$PATH python decompress_run.py -E E -K lzma -I "$W/ls_out/$s/" \
    -T ../template/ -O "$W/ls_rest" -TN 8 > "$W/lsd.out" 2>&1) || true
  rest=$(ls -v "$W/ls_rest/$s"/*.col 2>/dev/null || true)
  # restored = the segments in order; LogShrink adds a final newline when the input has none
  if [ -n "$rest" ] && cmp -s <(cat $rest) "$f"; then chk=lossless
  elif [ -n "$rest" ] && cmp -s <(cat $rest | head -c "$raw") "$f" && [ "$(cat $rest | wc -c)" -eq $((raw + 1)) ]; then
    chk="lossless + final newline"
  else chk=FAILED; fi
  printf "%s\tLogShrink\tdefault\t%s\t%s\t%s\t%s\t%s\n" "$s" "$raw" "$size" "$cs" "$cm" "$chk" >> "$OUT"
  echo "$s done" >&2
done
