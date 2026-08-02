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
gcloud compute ssh ${VM} --zone=${ZONE} --project=${PROJECT} --command="
  set -e

  # Stop the running server. The pid file can be stale (or written by a
  # different user), so fall back to matching the process name. Match on the
  # NAME only -- never 'pkill -f webtransport', which also matches this SSH
  # command and would kill the session. Kernel truncates comm to 15 chars.
  if [ -f /tmp/wt-server.pid ]; then
    sudo kill \$(cat /tmp/wt-server.pid) 2>/dev/null || true
  fi
  sudo pkill '^webtransport-ch' 2>/dev/null || true
  for i in \$(seq 1 15); do
    pgrep '^webtransport-ch' >/dev/null 2>&1 || break
    sleep 1
  done
  sudo pkill -9 '^webtransport-ch' 2>/dev/null || true
  sleep 1
  if pgrep '^webtransport-ch' >/dev/null 2>&1; then
    echo 'ERROR: could not stop the running server'; exit 1
  fi

  # Keep the outgoing binary so a failed rollout can be rolled back. The old
  # process holds a deleted inode once we rm, so this is the only copy.
  sudo cp ${REMOTE_BIN} /home/ubuntu/wt-server-previous 2>/dev/null || true
  sudo rm -f ${REMOTE_BIN} /tmp/wt-cert.pem /tmp/wt-key.pem
  sudo cp /tmp/webtransport-chat ${REMOTE_BIN}
  sudo chmod +x ${REMOTE_BIN}

  # Stale /tmp files may be owned by a different user from an earlier deploy,
  # so clear them as root. The redirect must also run under sudo -- otherwise
  # the calling shell performs it as the SSH user and fails on a root-owned log.
  sudo rm -f /tmp/wt-server.log /tmp/wt-server.pid
  cd /home/ubuntu/WebTransportArena
  # WT_CERT_DIR persists the self-signed cert across deploys. Without it the cert is
  # regenerated on every restart, which invalidates the browser security exception
  # every single player has already clicked through.
  sudo mkdir -p /home/ubuntu/wt-cert
  sudo sh -c 'WT_PORT=443 WT_CERT_DIR=/home/ubuntu/wt-cert nohup ./target/release/webtransport-chat > /tmp/wt-server.log 2>&1 & echo \$! > /tmp/wt-server.pid'
  sleep 3

  # Verify it actually came up; the old script reported success unconditionally.
  NEWPID=\$(cat /tmp/wt-server.pid 2>/dev/null)
  if [ -n \"\$NEWPID\" ] && sudo kill -0 \"\$NEWPID\" 2>/dev/null; then
    echo \"server running (pid \$NEWPID)\"
    sudo tail -5 /tmp/wt-server.log
  else
    echo 'ERROR: server failed to start'
    sudo cat /tmp/wt-server.log 2>/dev/null
    exit 1
  fi
"
echo "  $(( $(date +%s) - T ))s"

rm -f ./webtransport-chat
TOTAL=$(( $(date +%s) - TOTAL_START ))
echo ""
echo "=== Deployed in ${TOTAL}s ==="
