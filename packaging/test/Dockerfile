# A Debian 13 machine with systemd, to install the packages in as on a server.
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        apt-utils ca-certificates curl dbus gpg gpg-agent gpgv python3 systemd systemd-sysv \
    && rm -f /usr/sbin/policy-rc.d
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
