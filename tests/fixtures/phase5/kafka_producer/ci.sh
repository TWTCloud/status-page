#!/usr/bin/env bash
set -euo pipefail

rustup toolchain install stable --profile minimal

fixture_dir=$(mktemp -d)
container="phase5-kafka-${fixture_dir##*.}"
cleanup() {
  docker rm -f "$container" >/dev/null 2>&1 || true
  rm -rf "$fixture_dir"
}
trap cleanup EXIT
umask 077

# Use the same port inside and outside the container so both the runner and
# the CLI inside the broker can follow its advertised address.
port=$(python3 - <<'PY'
import socket
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    print(sock.getsockname()[1])
PY
)
cluster_id=$(python3 - <<'PY'
import base64
import uuid
# Un « - » en tête serait lu comme une option par kafka-storage.
print(base64.urlsafe_b64encode(uuid.uuid4().bytes).decode().rstrip("=").replace("-", "_"))
PY
)
admin_password=$(openssl rand -hex 24)
writer_password=$(openssl rand -hex 24)
reader_password=$(openssl rand -hex 24)
wrong_password=$(openssl rand -hex 24)
keystore_password=$(openssl rand -hex 24)
if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
  for secret in "$admin_password" "$writer_password" "$reader_password" "$wrong_password" "$keystore_password"; do
    printf '::add-mask::%s\n' "$secret"
  done
fi

openssl req -new -x509 -newkey rsa:2048 -nodes -days 2 -subj '/CN=Kafka Fixture CA' \
  -addext 'basicConstraints=critical,CA:TRUE' -addext 'keyUsage=critical,keyCertSign,cRLSign' \
  -keyout "$fixture_dir/ca.key" -out "$fixture_dir/ca.pem" 2>/dev/null
openssl req -new -newkey rsa:2048 -nodes -subj '/CN=localhost' \
  -keyout "$fixture_dir/leaf.key" -out "$fixture_dir/leaf.csr" 2>/dev/null
cat > "$fixture_dir/leaf.ext" <<'EXT'
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=DNS:localhost,IP:127.0.0.1
EXT
openssl x509 -req -in "$fixture_dir/leaf.csr" -CA "$fixture_dir/ca.pem" \
  -CAkey "$fixture_dir/ca.key" -CAcreateserial -days 1 -extfile "$fixture_dir/leaf.ext" \
  -out "$fixture_dir/leaf.pem"
mkdir "$fixture_dir/broker"
cp "$fixture_dir/ca.pem" "$fixture_dir/broker/ca.pem"
openssl pkcs12 -export -in "$fixture_dir/leaf.pem" -inkey "$fixture_dir/leaf.key" \
  -certfile "$fixture_dir/ca.pem" -name fixture-broker -out "$fixture_dir/broker/server.p12" \
  -passout fd:3 3<<<"$keystore_password"

cat > "$fixture_dir/broker/server.properties" <<EOF_CONFIG
process.roles=broker,controller
node.id=1
controller.quorum.voters=1@127.0.0.1:29093
controller.listener.names=CONTROLLER
inter.broker.listener.name=INTERNAL
listeners=CLIENT://0.0.0.0:$port,INTERNAL://127.0.0.1:29092,CONTROLLER://127.0.0.1:29093
advertised.listeners=CLIENT://127.0.0.1:$port,INTERNAL://127.0.0.1:29092
listener.security.protocol.map=CLIENT:SASL_SSL,INTERNAL:PLAINTEXT,CONTROLLER:PLAINTEXT
listener.name.client.sasl.enabled.mechanisms=SCRAM-SHA-256
listener.name.client.scram-sha-256.sasl.jaas.config=org.apache.kafka.common.security.scram.ScramLoginModule required;
listener.name.client.ssl.keystore.type=PKCS12
listener.name.client.ssl.keystore.location=/fixture/server.p12
listener.name.client.ssl.keystore.password=$keystore_password
listener.name.client.ssl.key.password=$keystore_password
authorizer.class.name=org.apache.kafka.metadata.authorizer.StandardAuthorizer
super.users=User:fixture-admin;User:ANONYMOUS
allow.everyone.if.no.acl.found=false
auto.create.topics.enable=false
default.replication.factor=1
min.insync.replicas=1
offsets.topic.replication.factor=1
transaction.state.log.replication.factor=1
transaction.state.log.min.isr=1
log.dirs=/tmp/kafka-data
EOF_CONFIG

cat > "$fixture_dir/broker/admin.properties" <<EOF_CONFIG
security.protocol=SASL_SSL
sasl.mechanism=SCRAM-SHA-256
sasl.jaas.config=org.apache.kafka.common.security.scram.ScramLoginModule required username="fixture-admin" password="$admin_password";
ssl.truststore.type=PEM
ssl.truststore.location=/fixture/ca.pem
request.timeout.ms=2000
default.api.timeout.ms=4000
EOF_CONFIG

cat > "$fixture_dir/broker/scram.env" <<EOF_CONFIG
cluster_id=$cluster_id
admin_password=$admin_password
writer_password=$writer_password
reader_password=$reader_password
EOF_CONFIG

image='apache/kafka:4.1.2@sha256:5cc2a2fd93fa2687b44015eee04fb2c3edd9e526bd64bf8bec5ff1e268772e0e'
docker run --detach --name "$container" --user "$(id -u):$(id -g)" \
  --publish "127.0.0.1:$port:$port" --env LOG_DIR=/tmp/kafka-logs \
  --env 'KAFKA_HEAP_OPTS=-Xms256m -Xmx512m' \
  --mount "type=bind,source=$fixture_dir/broker,target=/fixture,readonly" \
  --entrypoint bash "$image" -ec '
    set -u
    source /fixture/scram.env
    /opt/kafka/bin/kafka-storage.sh format --cluster-id "$cluster_id" --config /fixture/server.properties \
      --add-scram "SCRAM-SHA-256=[name=fixture-admin,password=$admin_password]" \
      --add-scram "SCRAM-SHA-256=[name=fixture-writer,password=$writer_password]" \
      --add-scram "SCRAM-SHA-256=[name=fixture-reader,password=$reader_password]"
    exec /opt/kafka/bin/kafka-server-start.sh /fixture/server.properties
  ' >/dev/null

kafka_cli() {
  local tool=$1
  shift
  timeout 12s docker exec "$container" "/opt/kafka/bin/kafka-$tool.sh" \
    --bootstrap-server "127.0.0.1:$port" --command-config /fixture/admin.properties "$@"
}

ready=false
for ((attempt = 0; attempt < 30; attempt++)); do
  if kafka_cli topics --list >/dev/null 2>&1; then
    ready=true
    break
  fi
  if [[ "$(docker inspect --format '{{.State.Running}}' "$container")" != true ]]; then
    break
  fi
  sleep 1
done
if [[ "$ready" != true ]]; then
  echo 'Kafka fixture did not become ready' >&2
  docker logs --tail 80 "$container" >&2
  exit 1
fi

topic=monitor-fixture
missing_topic=missing-monitor-fixture
kafka_cli topics --create --topic "$topic" --partitions 1 --replication-factor 1 \
  --config retention.ms=600000 >/dev/null
# Kafka 4.1 accepts a topic WRITE ACL for non-transactional idempotent writes.
kafka_cli acls --add --allow-principal User:fixture-writer --operation Write --topic "$topic" >/dev/null
kafka_cli acls --add --allow-principal User:fixture-reader --operation Read --topic "$topic" >/dev/null
kafka_cli acls --add --allow-principal User:fixture-reader --operation Describe --topic "$missing_topic" >/dev/null

export KAFKA_FIXTURE_PORT="$port"
export KAFKA_FIXTURE_CA="$fixture_dir/ca.pem"
export KAFKA_FIXTURE_TOPIC="$topic"
export KAFKA_FIXTURE_MISSING_TOPIC="$missing_topic"
export KAFKA_FIXTURE_WRITER_PASSWORD="$writer_password"
export KAFKA_FIXTURE_READER_PASSWORD="$reader_password"
export KAFKA_FIXTURE_WRONG_PASSWORD="$wrong_password"
cargo +stable test --locked --features probe-kafka-producer --test phase5_kafka_producer -- --ignored
