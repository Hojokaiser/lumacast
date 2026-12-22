# LumaCast privacy policy

Last updated: 21 December 2026

LumaCast does not collect, sell or share personal data. It has no accounts, ads,
analytics or crash reporting, and it sends nothing to the developer.

**Casting.** Picture and sound from a device you cast go straight to LumaCast over your local
network or Wi-Fi Direct. LumaCast shows them and does not record them. If you use the
keyboard and mouse feature, your input goes to the device that is casting.

**What other devices nearby can see.** So that they can find it, LumaCast announces the receiver's
name and its network address on your local network and over Wi-Fi Direct.

**Cisco's video decoder (Linux).** The Linux AppImage downloads Cisco's OpenH264 video decoder
from ciscobinary.openh264.org on its first start (the Flatpak gets it while installing). Like any download,
this shows Cisco your network address. Nothing else is sent, and LumaCast makes no other internet connections.

**What stays on your device.** LumaCast saves its settings. It writes a log file for troubleshooting only
if you switch on **Log file** in the settings (it's off unless you do). The log starts fresh each time the app
starts, and can contain the names and network addresses of devices that cast to you. It is never sent anywhere.
Uninstalling the app and its data removes both.

**Permissions.** LumaCast uses network access and Wi-Fi information to receive casts. On Android, the
notification permission is used to enter the pairing code for the optional helper, and the optional helper uses
Android's own debugging feature, on the device itself, to announce the receiver.

**Contact.** Questions: open an issue in the LumaCast repository on GitHub.
