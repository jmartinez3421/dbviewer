#!/bin/sh
# Arranca lo que necesita la prueba de Sentinel: un principal (6390) y su réplica (6391), con la
# contraseña `clave`, y dos Sentinel que vigilan el grupo `grupo`. El del puerto 26379 no pide
# contraseña; el del 26380, sí.
set -e
docker run -d --name redis-sentinel --network host redis:8 sh -c '
  server="redis-server --bind 127.0.0.1 --requirepass clave --masterauth clave --daemonize yes"
  $server --port 6390
  $server --port 6391 --replicaof "127.0.0.1 6390"
  for port in 26379 26380; do
    cat > /tmp/$port.conf <<END
bind 127.0.0.1
port $port
daemonize yes
sentinel monitor grupo 127.0.0.1 6390 1
sentinel auth-pass grupo clave
sentinel sentinel-pass clave
END
  done
  echo "requirepass clave" >> /tmp/26380.conf
  redis-sentinel /tmp/26379.conf
  redis-sentinel /tmp/26380.conf
  sleep infinity'
# Hasta que los Sentinel conocen a la réplica no pueden cambiar de principal.
for _ in $(seq 60); do
  if docker exec redis-sentinel redis-cli -p 26379 sentinel replicas grupo 2>/dev/null \
    | grep -A1 master-link-status | grep -q ok; then
    exit 0
  fi
  sleep 1
done
exit 1
