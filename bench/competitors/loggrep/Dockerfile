# LogGrep (EuroSys'23, Apache-2.0) for benchmarking: THULR (compress one block), thulr_cmdline (search a folder of blocks).
# The source is cloned at a pinned commit inside the build and never lands in our repo.
# Build:  docker build -t lzcore-bench-loggrep:a9478ff bench/competitors/loggrep
# Ubuntu 18.04 (gcc 7.5) on purpose: the code has non-void functions without a return (e.g. LogPattern::SetContent);
# gcc >= 8 at -O2 treats that as unreachable and thulr_cmdline aborts (bad_array_new_length) on ubuntu:24.04.
# Built natively for the host (tested on arm64), no source patches. Authors' makefile builds THULR without -O (kept as shipped; -O2 is ~24% faster,
# same output).
FROM ubuntu:18.04
ARG LOGGREP_COMMIT=a9478fff34f7bb2501aa9bbde44d163d866a2d96
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates git build-essential python3 \
    && rm -rf /var/lib/apt/lists/*
RUN git clone https://github.com/THUBear-wjy/LogGrep.git /LogGrep \
    && cd /LogGrep && git checkout "$LOGGREP_COMMIT" \
    && rm -f compression/THULR output/thulr_cmdline cmdline_loggrep/thulr_cmdline compression/LZMA/liblzma.a
# The shipped liblzma.a and binaries are x86-64: rebuild the LZMA SDK subset for this arch, then the two tools
# with the authors' makefiles unchanged.
RUN cd /LogGrep/compression/LZMA && make CC=gcc \
    && cd /LogGrep/compression && make \
    && mkdir -p /LogGrep/output && cd /LogGrep/cmdline_loggrep && make \
    && ls -l /LogGrep/compression/THULR /LogGrep/cmdline_loggrep/thulr_cmdline
WORKDIR /LogGrep
