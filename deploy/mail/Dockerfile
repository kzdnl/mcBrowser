FROM debian:bookworm-slim
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends postfix ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && postconf -e 'myhostname = browser.mcdev.su' 'myorigin = $myhostname' \
       'mydestination = $myhostname, localhost' 'inet_interfaces = 127.0.0.1' 'inet_protocols = ipv4' \
       'mynetworks = 127.0.0.1/32' 'smtpd_relay_restrictions = permit_mynetworks, reject' \
       'smtp_tls_security_level = may' 'smtp_tls_CAfile = /etc/ssl/certs/ca-certificates.crt' \
       'maillog_file = /dev/stdout' 'maximal_queue_lifetime = 10m' 'bounce_queue_lifetime = 10m' \
    && postconf -F smtp/inet/chroot=n smtp/unix/chroot=n relay/unix/chroot=n \
    && sed -i -E 's/^smtp[[:blank:]]+inet[[:blank:]]/18466     inet /' /etc/postfix/master.cf \
    && postconf -M 18466/inet
CMD ["postfix", "start-fg"]
