FROM debian:trixie
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    kitty xvfb openbox xdotool imagemagick x11-utils x11-apps xauth dbus-x11 \
    libgl1-mesa-dri libegl1 mesa-utils mesa-vulkan-drivers libvulkan1 fonts-dejavu-core fontconfig \
    sway xwayland libwayland-client0 libwayland-cursor0 libxkbcommon0 libxkbcommon-x11-0 \
    libx11-xcb1 libxcursor1 libxrandr2 libxi6 jq \
    kwin-wayland gnome-shell gnome-settings-daemon systemd dbus-daemon libglib2.0-bin \
    curl ca-certificates build-essential pkg-config procps iproute2 stress-ng sudo \
    && rm -rf /var/lib/apt/lists/*
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable -c clippy,rustfmt \
    && /root/.cargo/bin/rustup target add x86_64-pc-windows-gnu
ENV PATH=/root/.cargo/bin:$PATH LIBGL_ALWAYS_SOFTWARE=1 CARGO_TARGET_DIR=/target
WORKDIR /src
