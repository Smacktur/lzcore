#!/usr/bin/env bash
# Download Loghub 1.0 (Zenodo record 8196385) and prepare one log file per system:
#   $DATA/<System>/<System>.log, then print its SHA-256 and compare with bench/datasets.sha256.
#
# Usage: bench/fetch_loghub.sh [--thunderbird] [--keep] [System ...]
#   DATA      output directory (default: bench/data)
#   ARCHIVES  where the downloaded archives go (default: $DATA/archives); existing archives with
#             the right MD5 are not downloaded again
#   --thunderbird  also Thunderbird (2.0 GB download, 31.8 GB unpacked) and Thunderbird1G, its first GiB
#   --keep         keep the unpacked archives in $DATA/_x (by default only the prepared files stay)
#
# 14 systems: 0.47 GB of archives, 3.0 GB prepared, up to 2.8 GB more while Spark is unpacked.
# Needs curl, unzip, tar, python3.
#
# Preparation (the files the published numbers were measured on):
#   Android = Android_v1, HDFS = HDFS_v1, OpenSSH = SSH.log;
#   OpenStack = openstack_*.log concatenated in byte order of their names;
#   Hadoop = all container logs (*/*.log) in byte order of their paths, a newline added to a file that
#   does not end with one; Spark = the same, stopped after the file that brings the total to 200 MiB
#   (606 files, 209751424 bytes); Thunderbird1G = first 1 GiB of Thunderbird, cut at the last line end.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
DATA=${DATA:-$HERE/data}
ARCHIVES=${ARCHIVES:-$DATA/archives}
BASE=https://zenodo.org/records/8196385/files
TB=0; KEEP=0; SYSTEMS=()
for a in "$@"; do
  case $a in
    --thunderbird) TB=1 ;;
    --keep) KEEP=1 ;;
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    *) SYSTEMS+=("$a") ;;
  esac
done
if [ ${#SYSTEMS[@]} -eq 0 ]; then
  SYSTEMS=(Android Apache BGL Hadoop HDFS HealthApp HPC Linux Mac OpenSSH OpenStack Proxifier Spark Zookeeper)
  [ $TB = 1 ] && SYSTEMS+=(Thunderbird)
fi

# system -> archive name and MD5 as listed by Zenodo
archive() {
  case $1 in
    Android) echo "Android_v1.zip 3b35b3cc00d577a510cf9f416d59b3b3" ;;
    Apache) echo "Apache.tar.gz de9a42d12f9b60612631c67a5a9f8628" ;;
    BGL) echo "BGL.zip 4452953c470f2d95fcb32d5f6e733f7a" ;;
    Hadoop) echo "Hadoop.zip 34e28a9943704fd54933e2b455829fcc" ;;
    HDFS) echo "HDFS_v1.zip 76a24b4d9a6164d543fb275f89773260" ;;
    HealthApp) echo "HealthApp.tar.gz cec2cca71da9c4f8e33eaa9b215f1b90" ;;
    HPC) echo "HPC.zip 15b3bcf44cf5c98e35451efa22a0de77" ;;
    Linux) echo "Linux.tar.gz 6d1802d7778126f21c001c6aa7b6b106" ;;
    Mac) echo "Mac.tar.gz e5d0558b6ec661c739e77c7ff1b71498" ;;
    OpenSSH) echo "SSH.tar.gz a44e40b4348697dabf2bba56885e0a38" ;;
    OpenStack) echo "OpenStack.tar.gz 66bd42c07837a094d9b0ea2d036b5713" ;;
    Proxifier) echo "Proxifier.tar.gz 2612fce12cc3d16599ddb3db8e9c477a" ;;
    Spark) echo "Spark.tar.gz 31ddaff179f6c1ae5203770138156b17" ;;
    Zookeeper) echo "Zookeeper.tar.gz 11458b4f9fa0911c238f5c1189d4f2d4" ;;
    Thunderbird) echo "Thunderbird.tar.gz 0891b048df2919dc78c99c4428686b44" ;;
    *) echo "unknown system: $1" >&2; exit 2 ;;
  esac
}

md5of() { python3 -c 'import hashlib,sys
h=hashlib.md5()
with open(sys.argv[1],"rb") as f:
    for b in iter(lambda: f.read(1<<24), b""): h.update(b)
print(h.hexdigest())' "$1"; }

fetch() {
  local name=$1 md5=$2 f=$ARCHIVES/$1
  if [ -f "$f" ] && [ "$(md5of "$f")" = "$md5" ]; then return; fi
  echo "download $BASE/$name?download=1" >&2
  curl -L --fail --retry 3 -C - -o "$f.part" "$BASE/$name?download=1"
  [ "$(md5of "$f.part")" = "$md5" ] || { echo "MD5 mismatch: $name" >&2; exit 1; }
  mv "$f.part" "$f"
}

unpack() {
  local f=$1 dir=$2
  rm -rf "$dir"; mkdir -p "$dir"
  case $f in
    *.zip) unzip -q "$f" -d "$dir" ;;
    *.tar.gz) tar -xzf "$f" -C "$dir" ;;
  esac
}

# prepare.py MODE OUT INPUT...: concatenate inputs into OUT (see header)
prepare() {
  python3 - "$@" <<'EOF'
import glob, os, sys
mode, out, src = sys.argv[1], sys.argv[2], sys.argv[3]
os.makedirs(os.path.dirname(out), exist_ok=True)
tmp = out + '.part'
if mode == 'tb1g':
    with open(src, 'rb') as f:
        d = f.read(1 << 30)
    open(tmp, 'wb').write(d[:d.rfind(b'\n') + 1])
else:
    pat = {'openstack': 'openstack_*.log', 'hadoop': '*/*.log', 'spark': '*/*.log'}[mode]
    files = sorted(glob.glob(os.path.join(src, pat)), key=lambda p: os.path.relpath(p, src).encode())
    n = 0
    with open(tmp, 'wb') as o:
        for p in files:
            d = open(p, 'rb').read()
            if mode != 'openstack' and d and not d.endswith(b'\n'):
                d += b'\n'
            o.write(d); n += len(d)
            if mode == 'spark' and n >= 200 << 20:
                break
os.replace(tmp, out)
EOF
}

mkdir -p "$DATA" "$ARCHIVES"
for s in "${SYSTEMS[@]}"; do
  read -r name md5 <<<"$(archive "$s")"
  fetch "$name" "$md5"
  out=$DATA/$s/$s.log
  mkdir -p "$DATA/$s"
  if [ "$s" = Thunderbird ]; then
    tar -xzOf "$ARCHIVES/$name" Thunderbird.log > "$out.part" && mv "$out.part" "$out"
    prepare tb1g "$DATA/Thunderbird1G/Thunderbird1G.log" "$out"
    continue
  fi
  x=$DATA/_x/${name%%.*}
  unpack "$ARCHIVES/$name" "$x"
  case $s in
    OpenSSH) mv "$x/SSH.log" "$out" ;;
    OpenStack) prepare openstack "$out" "$x" ;;
    Hadoop) prepare hadoop "$out" "$x" ;;
    Spark) prepare spark "$out" "$x" ;;
    *) mv "$x/$s.log" "$out" ;;
  esac
  [ $KEEP = 1 ] || rm -rf "$x"
  echo "prepared $out" >&2
done
[ $KEEP = 1 ] || rmdir "$DATA/_x" 2>/dev/null || true

# SHA-256 of every prepared file, compared with the reference list
python3 - "$DATA" "$HERE/datasets.sha256" <<'EOF'
import hashlib, os, sys
data, ref = sys.argv[1], sys.argv[2]
want = dict(reversed(l.split()) for l in open(ref) if l.strip())
bad = 0
for rel in want:
    p = os.path.join(data, rel)
    if not os.path.exists(p):
        continue
    h = hashlib.sha256()
    with open(p, 'rb') as f:
        for b in iter(lambda: f.read(1 << 24), b''):
            h.update(b)
    ok = h.hexdigest() == want[rel]
    bad += not ok
    print(f'{h.hexdigest()}  {rel}  {"OK" if ok else "MISMATCH"}')
sys.exit(1 if bad else 0)
EOF
