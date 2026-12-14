# CLP (YScope) core binaries 0.14.1: clp (compress and extract text logs), clg (search).
# Build: docker build -t lzcore-bench-clp:0.14.1 bench/competitors/clp
# The .deb comes from the official GitHub release and is checked against the release's SHA-256.
FROM ubuntu:24.04
ARG TARGETARCH
ARG CLP_VERSION=0.14.1
ARG SHA256_amd64=b04653c8e4ccc6fcdbda37e1d8f626e2d0e9af2b8b54fa6dc00c629871a47a7f
ARG SHA256_arm64=aeb7d2c355fa62b338a311b40bd05f90d424435d4fbc3374f61e85a6a2108d85
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl python3 \
    && arch=${TARGETARCH:-$(dpkg --print-architecture)} && deb=clp-core_${CLP_VERSION}-1_${arch}.deb \
    && curl -fsSL -o /tmp/$deb https://github.com/y-scope/clp/releases/download/v${CLP_VERSION}/$deb \
    && eval "want=\$SHA256_${arch}" && echo "$want  /tmp/$deb" | sha256sum -c - \
    && apt-get install -y --no-install-recommends /tmp/$deb \
    && rm -rf /var/lib/apt/lists/* /tmp/*.deb
WORKDIR /w
