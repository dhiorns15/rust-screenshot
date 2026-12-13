#!/bin/sh
# Installs the Linux packages (installer/linux/build-packages.sh) the way users do, each in a clean
# container of a distribution it's for, and checks that RSnip runs and that what it recommends
# came along: apt on Ubuntu, dnf on Fedora, zypper on openSUSE. Needs Docker.
set -eu
cd "$(dirname "$0")/.."
deb=$(cd target/debian && ls -t *.deb | head -1)
rpm=$(cd target/generate-rpm && ls -t *.rpm | head -1)

# RSnip runs, its app-menu entry is there, and so is GStreamer (with PipeWire and PulseAudio, and
# pactl for the sound) and Tesseract. RSnip records a test picture as a recording would be made, with
# whatever GStreamer pieces came along.
works='rsnip --write-icon /tmp/icon.png && test -s /tmp/icon.png
test -f /usr/share/applications/rsnip.desktop
command -v tesseract
command -v pactl
gst-inspect-1.0 --exists pipewiresrc
gst-inspect-1.0 --exists pulsesrc
rsnip --check-recording | tee /tmp/check'
# As H.264 MP4: x264 on Ubuntu, OpenH264 on Fedora (openSUSE's come from Packman, so it's WebM
# there); and it plays back in the library.
h264='grep -q "H.264 MP4" /tmp/check && grep -q "Playback works" /tmp/check'

run() {
    echo "== $1"
    docker run --rm -v "$PWD/target:/target:ro" "$1" sh -euxc "$2"
}

# apt leaves out a recommended package it can't install without a word, and the install's own
# output isn't shown. So for each one that didn't come along, ask apt for it alone, which says why.
left_out='for p in $(dpkg-deb -f /target/debian/'$deb' Recommends | sed "s/([^)]*)//g; s/|[^,]*//g; s/,/ /g"); do
    dpkg -s $p >/dev/null 2>&1 || apt-get install -s $p || true
done'

# The oldest Ubuntu it's for (it's built there, for glibc 2.39) and the newest. Each is brought up
# to date first, as a desktop is: apt won't upgrade a package that's already there for the sake of
# one that's only recommended, so on an image older than a security update to libstdc++ it left
# out Tesseract and GStreamer.
for ubuntu in ubuntu:24.04 ubuntu:26.04; do
    run $ubuntu "apt-get update -qq
apt-get upgrade -y -qq >/dev/null
apt-get install -y -qq -o APT::Install-Recommends=true /target/debian/$deb >/dev/null
$left_out
$works
$h264"
done
# The container images leave out recommended packages unless asked; a desktop installs them.
run fedora:latest "dnf install -y -q --setopt=install_weak_deps=True /target/generate-rpm/$rpm
$works
$h264"
run opensuse/tumbleweed "zypper --non-interactive -q install --recommends --allow-unsigned-rpm /target/generate-rpm/$rpm
$works"
echo "All packages install and run."
