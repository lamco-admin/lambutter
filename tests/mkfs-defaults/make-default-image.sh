#!/bin/sh
# Make a btrfs image with the newest mkfs.btrfs a distribution ships, and the
# reference tree to check it against.
#
#   make-default-image.sh [IMAGE PACKAGE-MANAGER NAME OUTDIR]
#
# On the host it starts IMAGE in a container (podman, or CONTAINER_ENGINE),
# which runs this script again with only the manager, NAME and OUTDIR's mount.
# The container writes OUTDIR/NAME.img, NAME.ref (the tree that went in, in the
# format tests/real_images.rs reads) and NAME.txt (the mkfs version and the
# superblock feature masks). The image is populated by `mkfs.btrfs --rootdir`,
# which writes from user space, so no mount, loop device or root is needed.
#
# Environment: MKFS_ARGS adds mkfs.btrfs options (the weekly run passes none, so
# it checks the distribution's defaults), IMAGE_SIZE sets the sparse image size
# (default 512M).
set -eu

if [ "$#" -eq 4 ]; then
  image=$1 manager=$2 name=$3 out=$(cd "$4" && pwd)
  exec "${CONTAINER_ENGINE:-podman}" run --rm --security-opt label=disable \
    -e MKFS_ARGS="${MKFS_ARGS:-}" -e IMAGE_SIZE="${IMAGE_SIZE:-512M}" \
    -v "$out:/out" \
    -v "$(cd "$(dirname "$0")" && pwd)/make-default-image.sh:/make.sh:ro" \
    "$image" sh /make.sh "$manager" "$name"
fi

manager=$1 name=$2
# A package install that fails halfway must stop the job here, not leave a
# container without the tools the script needs.
case $manager in
  dnf) dnf -y -q install btrfs-progs findutils coreutils >/dev/null ;;
  apt) export DEBIAN_FRONTEND=noninteractive
       apt-get update -qq >/dev/null &&
       apt-get install -y -qq btrfs-progs findutils coreutils >/dev/null ;;
  zyp) zypper -n -q install btrfs-progs findutils coreutils >/dev/null ;;
  pac) pacman -Sy --noconfirm btrfs-progs findutils coreutils >/dev/null ;;
  apk) apk add -q btrfs-progs findutils coreutils >/dev/null ;;
  *) echo "unknown package manager $manager" >&2; exit 2 ;;
esac
PATH=$PATH:/usr/sbin:/sbin
export PATH

for tool in mkfs.btrfs btrfs find sha256sum readlink wc head tr truncate sort; do
  command -v "$tool" >/dev/null || { echo "missing tool in this container: $tool" >&2; exit 2; }
done

tree=/tmp/tree
mkdir -p "$tree/boot/loader.1/entries" "$tree/boot/grub2" "$tree/boot/ostree/deploy-1"
head -c 3145728 /dev/zero | tr '\0' 'k' > "$tree/boot/ostree/deploy-1/vmlinuz-1"
head -c 700000 /dev/zero | tr '\0' 'i' > "$tree/boot/ostree/deploy-1/initramfs-1.img"
printf 'title t\nlinux /ostree/deploy-1/vmlinuz-1\n' > "$tree/boot/loader.1/entries/a.conf"
printf 'one\n' > "$tree/boot/one"
i=0
while [ "$i" -lt 300 ]; do
  printf 'entry %s\n' "$i" > "$tree/boot/grub2/f$(printf %03d "$i")"
  i=$((i + 1))
done
# The layout ostree and bootc use: a directory reached through symlinks.
ln -s loader.1 "$tree/boot/loader"
ln -s ostree/deploy-1/vmlinuz-1 "$tree/boot/vmlinuz"
ln -s ostree/deploy-1 "$tree/boot/current"
ln -s "$(head -c 600 /dev/zero | tr '\0' 'x')" "$tree/boot/long.link"

# One line per entry, as tests/real_images.rs prints them.
(cd "$tree" && find . -mindepth 1 | while read -r p; do
  p=${p#.}
  if [ -L "$tree$p" ]; then echo "l $p $(readlink "$tree$p")"
  elif [ -d "$tree$p" ]; then echo "d $p"
  else echo "f $p $(wc -c < "$tree$p" | tr -d ' ') $(sha256sum "$tree$p" | cut -d' ' -f1)"; fi
done) | sort > "/out/$name.ref"

# 300 grub2 files, four directories and the files and links above: if the
# listing came out short, a tool in this container misbehaved, and an empty
# reference would let the comparison pass without reading anything.
lines=$(wc -l < "/out/$name.ref" | tr -d ' ')
if [ "$lines" -lt 300 ] || ! grep -q '^f /boot/ostree/deploy-1/vmlinuz-1 3145728 ' "/out/$name.ref"; then
  echo "reference tree is empty or short ($lines lines)" >&2
  exit 2
fi

rm -f "/out/$name.img"
truncate -s "${IMAGE_SIZE:-512M}" "/out/$name.img"
# shellcheck disable=SC2086
mkfs.btrfs -q -f ${MKFS_ARGS:-} --rootdir "$tree" "/out/$name.img"
{
  mkfs.btrfs --version
  echo "mkfs arguments: ${MKFS_ARGS:-none}"
  btrfs inspect-internal dump-super "/out/$name.img" |
    grep -E '^(csum_type|nodesize|sectorsize|incompat_flags|compat_ro_flags|num_devices)' | tr -s ' ' | tr '\n' ';'
  echo
} > "/out/$name.txt" 2>&1
cat "/out/$name.txt"
