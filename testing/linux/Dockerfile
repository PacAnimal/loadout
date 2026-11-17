FROM debian:trixie
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    kitty xvfb openbox xdotool imagemagick x11-utils x11-apps xauth dbus-x11 \
    libgl1-mesa-dri mesa-utils fonts-dejavu-core fontconfig \
    curl ca-certificates build-essential pkg-config procps iproute2 stress-ng \
    && rm -rf /var/lib/apt/lists/*
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable -c clippy,rustfmt
ENV PATH=/root/.cargo/bin:$PATH LIBGL_ALWAYS_SOFTWARE=1 CARGO_TARGET_DIR=/target
WORKDIR /src
