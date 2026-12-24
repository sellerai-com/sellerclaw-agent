# A small stand-in for the agent's image: the same doors, nothing behind them. For the live tests in
# tests/container.rs, which want three versions of it:
#   for v in one two broken; do podman build -t localhost/scdesk-container-standin:$v --build-arg V=$v .; done
FROM mirror.gcr.io/library/nginx:1.27-alpine
ARG V
RUN adduser -D -u 1000 node && mkdir -p /app /data && echo '{"local_api_key":"k"}' >/data/secrets.json
COPY agent.conf /etc/nginx/conf.d/default.conf
COPY --chmod=755 python /usr/local/bin/python
RUN echo "$V" >/version && if [ "$V" = broken ]; then echo "broken on purpose" >/etc/nginx/nginx.conf; fi
STOPSIGNAL SIGTERM
