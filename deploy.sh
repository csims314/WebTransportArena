#!/bin/bash
set -e

PROJECT="webtransport-arena"
ZONE="us-central1-a"
VM="webtransport-arena"
REMOTE_BIN="/home/ubuntu/WebTransportArena/target/release/webtransport-chat"
TOTAL_START=$(date +%s)

echo "=== 1/4 Docker build (linux/amd64) ==="
T=$(date +%s)
docker build --platform linux/amd64 -t webtransport-arena-amd64 . 2>&1 | grep -E '(DONE|naming|error|Error)' | tail -3
echo "  $(( $(date +%s) - T ))s"

echo "=== 2/4 Extract binary ==="
T=$(date +%s)
docker rm -f tmp 2>/dev/null || true
docker create --platform linux/amd64 --name tmp webtransport-arena-amd64 >/dev/null
docker cp tmp:/usr/local/bin/webtransport-chat ./webtransport-chat
docker rm tmp >/dev/null
file ./webtransport-chat | grep -q x86-64 || { echo "ERROR: wrong arch"; exit 1; }
echo "  $(( $(date +%s) - T ))s"

echo "=== 3/4 Upload to VM ==="
T=$(date +%s)
gcloud compute scp ./webtransport-chat ${VM}:/tmp/webtransport-chat \
  --zone=${ZONE} --project=${PROJECT} 2>&1
echo "  $(( $(date +%s) - T ))s"

echo "=== 4/4 Swap + restart ==="
T=$(date +%s)
# Kill old process (if PID file exists)
gcloud compute ssh ${VM} --zone=${ZONE} --project=${PROJECT} --command="
  if [ -f /tmp/wt-server.pid ]; then
    sudo kill \$(cat /tmp/wt-server.pid) 2>/dev/null
    sleep 2
  fi
" 2>/dev/null || true
# Deploy new binary and start
gcloud compute ssh ${VM} --zone=${ZONE} --project=${PROJECT} --command="
  sudo rm -f ${REMOTE_BIN} /tmp/wt-cert.pem /tmp/wt-key.pem
  sudo cp /tmp/webtransport-chat ${REMOTE_BIN}
  sudo chmod +x ${REMOTE_BIN}
  cd /home/ubuntu/WebTransportArena
  sudo WT_PORT=443 nohup ./target/release/webtransport-chat > /tmp/wt-server.log 2>&1 &
  echo \$! > /tmp/wt-server.pid
  sleep 3
  cat /tmp/wt-server.log
"
echo "  $(( $(date +%s) - T ))s"

rm -f ./webtransport-chat
TOTAL=$(( $(date +%s) - TOTAL_START ))
echo ""
echo "=== Deployed in ${TOTAL}s ==="
