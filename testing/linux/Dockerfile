FROM debian:trixie
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    xvfb openbox xdotool imagemagick x11-utils x11-apps xauth dbus-x11 \
    libgl1-mesa-dri libegl1 mesa-utils mesa-vulkan-drivers libvulkan1 fonts-dejavu-core fontconfig \
    sway xwayland libwayland-client0 libwayland-cursor0 libxkbcommon0 libxkbcommon-x11-0 \
    libx11-xcb1 libxcursor1 libxrandr2 libxi6 jq \
    kwin-wayland gnome-shell gnome-settings-daemon systemd dbus-daemon libglib2.0-bin \
    curl ca-certificates build-essential gcc-mingw-w64-x86-64 pkg-config procps iproute2 stress-ng sudo \
    && rm -rf /var/lib/apt/lists/*
# kitty from its own release, the version the reference config was made with (Debian's is older and draws
# OSC 66 text bold, which 0.49 does not): the parity test compares the GUI with that kitty
ARG KITTY_VERSION=0.49.2
ARG KITTY_SHA256_arm64=0c81a995614426cccf0fecaf7d104d47cd63bbccf173d14976e9f92e3d60fce6
ARG KITTY_SHA256_x86_64=d573618b911e9c461bd421b96c13c74c7f1cb2f1ac9c327818d4ff84366cf5c6
RUN arch="$(uname -m | sed 's/aarch64/arm64/')" \
    && curl -sSfL "https://github.com/kovidgoyal/kitty/releases/download/v$KITTY_VERSION/kitty-$KITTY_VERSION-$arch.txz" \
        -o /tmp/kitty.txz \
    && sum="$(if [ "$arch" = arm64 ]; then echo "$KITTY_SHA256_arm64"; else echo "$KITTY_SHA256_x86_64"; fi)" \
    && echo "$sum  /tmp/kitty.txz" | sha256sum -c - \
    && mkdir -p /opt/kitty && tar -xJf /tmp/kitty.txz -C /opt/kitty && rm /tmp/kitty.txz \
    && ln -s /opt/kitty/bin/kitty /opt/kitty/bin/kitten /usr/local/bin/ \
    && kitty --version
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable -c clippy,rustfmt \
    && /root/.cargo/bin/rustup target add x86_64-pc-windows-gnu
ENV PATH=/root/.cargo/bin:$PATH LIBGL_ALWAYS_SOFTWARE=1 CARGO_TARGET_DIR=/target
WORKDIR /src
