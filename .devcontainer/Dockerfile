FROM rust:1-bookworm

# Install clang and fast native linkers (mold + lld) for low-latency Ichor linking
RUN apt-get update && apt-get install -y --no-install-recommends \
    clang \
    lld \
    mold \
    binutils \
    python3 \
    git \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*

# Verify that at least one fast linker (mold or ld.lld) is installed and executable
RUN (command -v mold || command -v ld.lld) && clang --version

WORKDIR /workspaces/Ichor
