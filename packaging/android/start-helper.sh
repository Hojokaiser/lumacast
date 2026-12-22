#!/usr/bin/env bash
# Makes the LumaCast Android TV app appear in Win+K. Run once after each TV restart:
#   ./start-helper.sh 192.168.1.60
# Needs "Network debugging" on in the TV's Developer options, the app installed and opened, and adb.
set -euo pipefail
tv="${1:?usage: $0 <TV IP address>}:5555"
adb connect "$tv"
echo 'If the TV asks "Allow network debugging?", choose Always allow.'
adb -s "$tv" wait-for-device
adb -s "$tv" shell 'P=io.github.lumacast; pkill -f $P.Helper; CLASSPATH=$(pm path $P.Lumacast | cut -d: -f2) nohup app_process / $P.Helper > /data/local/tmp/lumacast-helper.log 2>&1 &'
sleep 3
adb -s "$tv" shell cat /data/local/tmp/lumacast-helper.log
echo 'Done. The TV shows "Visible in Win + K" when it works.'
