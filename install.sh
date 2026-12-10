#!/bin/bash
set -e
set -o pipefail

echo "Starting bilistream deployment on Debian 12..."

echo -e "\n\033[1;32m[1/5] Updating system packages\033[0m"
apt-get update

# Install required packages
echo -e "\n\033[1;32m[2/5] Installing dependencies\033[0m"
apt-get install -y --no-install-recommends ffmpeg python3-venv screen curl unzip ca-certificates
TOOLS_DIR="${BILISTREAM_TOOLS_DIR:-/usr/local/lib/bilistream-tools}"
python3 -m venv "$TOOLS_DIR"
"$TOOLS_DIR/bin/python" -m pip install --upgrade streamlink 'yt-dlp[default]'
ln -sfn "$TOOLS_DIR/bin/streamlink" /usr/local/bin/streamlink
ln -sfn "$TOOLS_DIR/bin/yt-dlp" /usr/local/bin/yt-dlp

# yt-dlp uses Deno to solve YouTube JavaScript challenges.
echo -e "\n\033[1;32m[3/5] Installing Deno\033[0m"
if ! command -v deno >/dev/null 2>&1; then
    export DENO_INSTALL="${DENO_INSTALL:-/usr/local/lib/deno}"
    curl -fsSL https://deno.land/install.sh | sh -s -- --yes --no-modify-path
    ln -sfn "$DENO_INSTALL/bin/deno" /usr/local/bin/deno
fi
deno --version

# Install Twitch plugin for streamlink
echo -e "\n\033[1;32m[4/5] Setting up Streamlink plugins\033[0m"
INSTALL_DIR="${XDG_DATA_HOME:-${HOME}/.local/share}/streamlink/plugins"
mkdir -p "$INSTALL_DIR"
curl -L -o "$INSTALL_DIR/twitch.py" \
    'https://github.com/2bc4/streamlink-ttvlol/releases/latest/download/twitch.py'

echo -e "\n\033[1;32m[5/5] Installation completed successfully!\033[0m"
echo "You can now run bilistream and finish setup in the browser."
