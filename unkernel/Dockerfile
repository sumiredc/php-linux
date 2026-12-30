# unkernel のビルド用 (x86_64)。できたイメージごと材料として保管し、普段は作り直さない (README.md)。
# clang は配布版のビルドに使われた物と同じ版。apt.llvm.org は古い版を消すため、いずれ取得できなくなる。
FROM ubuntu:24.04@sha256:541f4bc68ba6724c7bbf055e3f8e9fd1be134f690a5521a22e7904249ed82f09
ADD --checksum=sha256:8b2a587ffd672c4687e7581dad4b2f6c1bb2ad6b480cd9771ba2ff48e0b8c75d --chmod=644 \
  https://apt.llvm.org/llvm-snapshot.gpg.key /etc/apt/keyrings/llvm.asc
RUN llvm='1:22.1.8~++20260714014902+ca7933e47d3a-1~exp1~20260714135019.80' \
  && apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates \
  && echo 'deb [signed-by=/etc/apt/keyrings/llvm.asc] https://apt.llvm.org/noble/ llvm-toolchain-noble-22 main' \
    >/etc/apt/sources.list.d/llvm.list \
  && apt-get update \
  && apt-get install -y --no-install-recommends \
    "clang-22=$llvm" "lld-22=$llvm" "llvm-22=$llvm" \
    bc bison bzip2 cmake curl flex g++ gcc git m4 make ninja-build patch perl python3 xz-utils \
  && rm -rf /var/lib/apt/lists/*
ENV PATH=/usr/lib/llvm-22/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
