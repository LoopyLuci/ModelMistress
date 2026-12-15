#!/bin/sh
# Builds the base image of the WSL2 sandbox backend. `WslSandbox::build_base` runs it as root inside a throw-away
# distro imported from a Debian or Ubuntu rootfs the owner supplies, then exports the result as the base tar.
# It is the one step that uses the network (package install); the finished image never runs with any.
# The guest helper is not part of the image: every run writes its own copy to /opt/mm.
set -eu
export DEBIAN_FRONTEND=noninteractive
printf 'nameserver 1.1.1.1\nnameserver 9.9.9.9\n' > /etc/resolv.conf
apt-get update -q
apt-get install -y -qq --no-install-recommends python3 bash coreutils util-linux tar git ca-certificates >/dev/null
id mm >/dev/null 2>&1 || useradd --create-home --shell /bin/bash --uid 1500 mm
mkdir -p /work /scratch /output /var/mm-run /opt/mm
chown root:root /opt/mm
chmod 755 /opt/mm
git config --system init.defaultBranch main
apt-get clean
rm -rf /var/lib/apt/lists/* /root/.cache /etc/resolv.conf
python3 -c 'import pwd; pwd.getpwnam("mm")'
echo mm-base-ready
