# The system SellerClaw's WSL distribution starts from: Alpine's shell and firewall tools, and Docker.
# Everything that a later version of the engine may change is in /opt/sellerclaw-engine/<version>: an
# update unpacks its folder beside the old one in the living distribution and moves `current`, so the
# agent and its data stay. Docker's own static builds do not depend on the system around them.
#
# Built by build.sh. The result is one archive, for `wsl --import` and for the update alike.

FROM mirror.gcr.io/library/alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf AS build
ARG VERSION
ARG DOCKER_SHA256_x86_64=6813af07af22b513006ef8c5a06ce9de8e19342274fdd300999ebd11ef5501d9
ARG DOCKER_SHA256_aarch64=99b00c61e432feedd1c723fb95c9d8b639e7d46948d527346764f467611d205f

RUN apk add --no-cache spdx-licenses-text tar
RUN apk add --no-cache --root /rootfs --initdb --keys-dir /etc/apk/keys --repositories-file /etc/apk/repositories \
        alpine-baselayout alpine-release busybox-binsh ca-certificates-bundle iptables iptables-legacy

RUN set -eu; \
    docker=docker-${VERSION%-*}.tgz arch=$(uname -m); \
    eval "sha=\$DOCKER_SHA256_$arch"; \
    for try in 1 2 3 4 5 6; do \
        wget -c -T 20 -O /tmp/$docker "https://download.docker.com/linux/static/stable/$arch/$docker" && break; \
        sleep $try; \
    done; \
    echo "$sha  /tmp/$docker" | sha256sum -c -; \
    mkdir -p "/rootfs/opt/sellerclaw-engine/$VERSION/bin"; \
    tar -xzf /tmp/$docker -C "/rootfs/opt/sellerclaw-engine/$VERSION/bin" --strip-components=1 \
        --exclude=docker/ctr --exclude=docker/docker-init

COPY engine/ /engine/
COPY etc/ /rootfs/etc/
COPY NOTICE /NOTICE
RUN set -eu; \
    engine=/rootfs/opt/sellerclaw-engine; \
    cp -R /engine/. "$engine/$VERSION/"; \
    ln -s "$VERSION" $engine/current; \
    # Docker takes the published ports of WSL's mirrored network right only when it finds this here.
    ln -s /init /rootfs/usr/bin/wslinfo; \
    # The certificates change more often than the system.
    mv /rootfs/etc/ssl/certs/ca-certificates.crt "$engine/$VERSION/"; \
    ln -s /opt/sellerclaw-engine/current/ca-certificates.crt /rootfs/etc/ssl/certs/ca-certificates.crt

# What it consists of, and under which licences.
RUN set -eu; \
    licenses=/rootfs/usr/share/licenses; \
    mkdir -p $licenses /out; \
    { \
        cat /NOTICE; \
        echo; \
        bin="/rootfs/opt/sellerclaw-engine/$VERSION/bin"; \
        "$bin/dockerd" --version; "$bin/docker" --version; "$bin/containerd" --version; "$bin/runc" --version; \
        echo; \
        awk -F: '/^P:/ { name = $2 } /^V:/ { version = $2 } /^L:/ { print name, version ": " $2 }' \
            /rootfs/lib/apk/db/installed | sort; \
    } > $licenses/NOTICE; \
    for license in Apache-2.0 GPL-2.0-only GPL-2.0-or-later LGPL-2.1-or-later MIT MPL-2.0; do \
        cp "/usr/share/spdx/text/$license.txt" $licenses/; \
    done; \
    cp $licenses/NOTICE /out/NOTICE

# Nothing in the archive tells when or where it was built.
RUN set -eu; \
    rm -rf /rootfs/dev/* /rootfs/lib/apk /rootfs/etc/apk /rootfs/var/cache/apk /rootfs/var/log/* /rootfs/tmp/*; \
    tar -C /rootfs --sort=name --numeric-owner --mtime=@0 --format=gnu -cf - $(ls -A /rootfs) \
        | gzip -n -9 > "/out/sellerclaw-engine-$(uname -m).tar.gz"

FROM scratch
COPY --from=build /out/ /
