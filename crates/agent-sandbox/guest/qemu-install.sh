#!/bin/sh
# Run as root inside a Debian-family machine the owner is building the QEMU sandbox image from, with the path of
# `qemu-guest.py` as the one argument. Installs what a run needs and makes the helper start at boot, then the machine
# can be shut down and its disk used as the image. This is the one step that needs the network; the finished image
# is only ever run with none. The per-run guest helper (`guest.py`) is not part of the image: the host sends it.
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -y -qq --no-install-recommends python3 bash coreutils util-linux tar git ca-certificates >/dev/null
id mm >/dev/null 2>&1 || useradd --create-home --shell /bin/bash --uid 1500 mm
mkdir -p /work /scratch /output /var/mm-run /opt/mm
install -m 755 -o root -g root "$1" /opt/mm/qemu-guest.py
cat > /etc/systemd/system/mm-run.service <<'UNIT'
[Unit]
Description=Sandbox run helper
After=local-fs.target

[Service]
ExecStart=/usr/bin/python3 /opt/mm/qemu-guest.py
StandardInput=null
StandardOutput=journal

[Install]
WantedBy=multi-user.target
UNIT
systemctl enable mm-run.service
git config --system init.defaultBranch main
apt-get clean
rm -rf /var/lib/apt/lists/* /root/.cache
python3 -c 'import pwd, tarfile; pwd.getpwnam("mm"); tarfile.data_filter'
echo mm-qemu-image-ready
