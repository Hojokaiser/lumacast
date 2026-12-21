# Host setup for Wi-Fi discovery

Windows only lists a receiver that answers Wi-Fi P2P discovery. Lumacast does that by
configuring the **host's** wpa_supplicant over the system D-Bus, so the host needs three things.

1. **wpa_supplicant with D-Bus and P2P.** It must run with `-u`. Debian, Ubuntu,
   Raspberry Pi OS and NetworkManager-managed setups already do this.
   ```sh
   busctl introspect fi.w1.wpa_supplicant1 /fi/w1/wpa_supplicant1 | head
   iw list | grep -A8 'valid interface combinations'   # look for P2P-device / P2P-GO
   ```
2. **Permission for your user.** wpa_supplicant only lets root configure it. In the app, turn on
   **Settings → Receiver → Phones & Win + K**: it asks for the admin password once and installs a
   policy for your user at `/etc/dbus-1/system.d/io.github.lumacast.Lumacast.conf`. Without a
   password prompt (headless, SSH):
   ```sh
   lumacast enable-phones      # Flatpak: flatpak run io.github.lumacast.Lumacast enable-phones; AppImage: ./lumacast-<version>-linux.AppImage enable-phones
   lumacast disable-phones     # removes it again
   ```
   Debian-style `netdev` group setups work too: see `lumacast-wpa_supplicant.conf`.
3. **Firewall.** Allow inbound TCP 7250 (MICE), UDP 1028 (video stream) and UDP 5353 (mDNS).
   ```sh
   sudo ufw allow 7250/tcp && sudo ufw allow 1028/udp && sudo ufw allow 5353/udp
   # or: sudo firewall-cmd --permanent --add-port={7250/tcp,1028/udp,5353/udp} && sudo firewall-cmd --reload
   ```

If D-Bus access fails, Lumacast logs `Wi-Fi P2P advertising unavailable` and keeps
running and shows "Phones & Win + K" as needing setup; PCs on your network can still cast.
