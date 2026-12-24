# The disk of the small Linux in which the agent runs on a Mac: Alpine's kernel, Docker, and what Lima
# expects of a guest, so that the first start installs nothing and never restarts.
#
# Nothing in it is worth keeping: what Docker stores is on a disk of its own (see lima.yaml), and a
# newer image simply takes the place of an older one.
#
# Built by build-image.sh.

FROM mirror.gcr.io/library/alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf AS build
ARG VERSION

# The packages wait in a cache, so that a lost connection does not start over.
RUN printf '%s\n' '#!/bin/sh' \
        'for try in 1 2 3 4 5 6; do apk add --timeout 20 --cache-dir /cache "$@" && exit; sleep 2; done; exit 1' \
        > /usr/local/bin/add; \
    chmod +x /usr/local/bin/add
RUN --mount=type=cache,id=sellerclaw-apk,target=/cache \
    add dosfstools e2fsprogs mtools qemu-img sfdisk spdx-licenses-text

RUN --mount=type=cache,id=sellerclaw-apk,target=/cache set -eu; \
    case $(uname -m) in x86_64) limine=limine-efi-x86_64 ;; aarch64) limine=limine-efi-aarch64 ;; esac; \
    mkdir -p /rootfs/etc/mkinitfs; \
    echo 'features="base ext4 virtio"' > /rootfs/etc/mkinitfs/mkinitfs.conf; \
    add --root /rootfs --initdb --keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories \
        alpine-base docker-engine docker-openrc e2fsprogs linux-firmware-none linux-virt openssh-server \
        sfdisk shadow sudo $limine

COPY etc/ /rootfs/etc/
RUN set -eu; \
    cp /etc/apk/repositories /rootfs/etc/apk/; \
    chmod 440 /rootfs/etc/sudoers.d/alpine; \
    # `*` instead of `!`: no password, but not locked for ssh.
    chroot /rootfs adduser -D -u 1000 alpine; \
    sed -i 's/^alpine:!/alpine:*/' /rootfs/etc/shadow; \
    install -d -m 700 -o 1000 -g 1000 /rootfs/home/alpine/.ssh; \
    mkdir -p /rootfs/mnt/lima-data; \
    on() { level=$1; shift; for service; do ln -s "/etc/init.d/$service" "/rootfs/etc/runlevels/$level/"; done; }; \
    on sysinit devfs dmesg hwdrivers mdev; \
    on boot acpid bootmisc hostname hwclock modules sysctl; \
    on default docker lima networking sshd; \
    on shutdown killprocs mount-ro

# What it consists of, and under which licences.
RUN set -eu; \
    licenses=/rootfs/usr/share/licenses; \
    mkdir -p $licenses /out; \
    { \
        echo "The engine of SellerClaw for Mac, $VERSION: unmodified packages of Alpine Linux, each under its own licence."; \
        echo "Sources and build scripts: https://gitlab.alpinelinux.org/alpine/aports, https://distfiles.alpinelinux.org"; \
        echo; \
        awk -F: '/^P:/ { name = $2 } /^V:/ { version = $2 } /^L:/ { print name, version ": " $2 }' \
            /rootfs/lib/apk/db/installed /rootfs/usr/lib/apk/db/installed 2>/dev/null | sort; \
    } > $licenses/NOTICE; \
    for license in Apache-2.0 GPL-2.0-only GPL-2.0-or-later LGPL-2.1-or-later MIT MPL-2.0; do \
        cp "/usr/share/spdx/text/$license.txt" $licenses/; \
    done; \
    cp $licenses/NOTICE /out/

# Both start the way Alpine's own cloud images do.
COPY limine/ /limine/
RUN set -eu; \
    mkdir -p /boot/EFI/BOOT /boot/limine; \
    cp "/limine/$(uname -m).conf" /boot/limine/limine.conf; \
    cp /rootfs/usr/share/limine/BOOT*.EFI /boot/EFI/BOOT/; \
    cp /rootfs/boot/vmlinuz-virt /rootfs/boot/initramfs-virt /boot/; \
    rm -rf /rootfs/boot/* /rootfs/usr/share/limine /rootfs/var/cache/apk/* /rootfs/dev/*

# The partitions are written in place. 1 GiB in all, as lima.yaml says; what is free takes nothing on
# the Mac.
RUN set -eu; \
    boot=64 system=958; \
    truncate -s $((1 + boot + system + 1))M /disk; \
    printf 'label: gpt\nstart=1MiB, size=%dMiB, type=U\nstart=%dMiB, size=%dMiB, type=L\n' \
        $boot $((1 + boot)) $system | sfdisk -q /disk; \
    mkfs.vfat --offset 2048 -F 32 -s 1 -n EFI /disk $((boot * 1024)); \
    mcopy -s -i /disk@@1M /boot/* ::/; \
    mke2fs -q -t ext4 -m 0 -L sellerclaw -d /rootfs -E offset=$(((1 + boot) * 1048576)) /disk ${system}M; \
    sfdisk --verify /disk; \
    qemu-img convert -c -O qcow2 /disk /out/disk.qcow2

FROM scratch
COPY --from=build /out/ /
