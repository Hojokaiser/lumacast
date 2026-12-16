package io.github.lumacast;

import android.content.AttributionSource;
import android.content.Context;
import android.content.ContextWrapper;
import android.net.wifi.ScanResult;
import android.net.wifi.p2p.WifiP2pDevice;
import android.net.wifi.p2p.WifiP2pGroup;
import android.net.wifi.p2p.WifiP2pInfo;
import android.net.wifi.p2p.WifiP2pManager;
import android.net.wifi.p2p.WifiP2pWfdInfo;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;

import java.io.BufferedReader;
import java.io.File;
import java.io.FileReader;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.lang.reflect.Method;
import java.net.InetAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/**
 * Lumacast Win+K discovery helper.
 *
 * Windows lists a Miracast receiver only when the receiver's Wi-Fi Direct probe responses
 * carry a Wi-Fi Display IE and, for Miracast over Infrastructure, the MICE WSC vendor
 * extension ([MS-MICE] 2.2.8). Android lets only privileged callers add those
 * (WifiP2pManager#setVendorElements needs OVERRIDE_WIFI_CONFIG), and the adb shell user
 * holds that permission on Android 13+. So this helper runs as shell, without root:
 *
 *   adb shell 'CLASSPATH=$(pm path io.github.lumacast.Lumacast | cut -d: -f2) \
 *       app_process / io.github.lumacast.Helper' &
 *
 * It connects to the Lumacast app on 127.0.0.1:7251, receives the receiver name and the
 * information elements (built and tested in Rust), publishes them, keeps the Wi-Fi Direct
 * radio listening, and reports success or the reason for failure back to the app.
 * Windows streams over the LAN (Wi-Fi or Ethernet). Phones (classic Miracast) find the same
 * Wi-Fi Display IE and set up a Wi-Fi Direct group with the TV; Android forms the group, and
 * this helper reports the phone's address and RTSP port to the app ("PEER"), which then pulls
 * the stream from the phone.
 */
public final class Helper {
    private static final String SHELL = "com.android.shell";
    private static final int SHELL_UID = 2000;
    private static final int PORT = 7251;
    private static final int EID_VENDOR_SPECIFIC = 221;

    private static WifiP2pManager manager;
    private static WifiP2pManager.Channel channel;
    private static Handler main;
    private static volatile OutputStream toApp;

    /** Makes system services believe the caller is com.android.shell (uid 2000). */
    private static final class ShellContext extends ContextWrapper {
        ShellContext(Context base) { super(base); }
        @Override public String getPackageName() { return SHELL; }
        @Override public String getOpPackageName() { return SHELL; }
        @Override public Context getApplicationContext() { return this; }
        @Override public AttributionSource getAttributionSource() {
            return new AttributionSource.Builder(SHELL_UID).setPackageName(SHELL).build();
        }
    }

    public static void main(String[] args) throws Exception {
        Looper.prepareMainLooper();
        main = new Handler(Looper.getMainLooper());
        log("starting (Android " + Build.VERSION.RELEASE + ", API " + Build.VERSION.SDK_INT + ")");

        Class<?> activityThread = Class.forName("android.app.ActivityThread");
        Object thread = activityThread.getMethod("systemMain").invoke(null);
        Context system = (Context) activityThread.getMethod("getSystemContext").invoke(thread);
        Context context = new ShellContext(system);

        Thread link = new Thread(new Runnable() {
            @Override public void run() {
                linkLoop();
            }
        }, "lumacast-link");
        link.setDaemon(true);
        link.start();
        manager = (WifiP2pManager) context.getSystemService(Context.WIFI_P2P_SERVICE);
        if (manager == null) {
            log("this device has no Wi-Fi Direct");
            System.exit(2);
        }
        // No lambdas anywhere: android.jar has no LambdaMetafactory to compile them against.
        final Context ctx = context;
        Thread connect = new Thread(new Runnable() {
            @Override public void run() {
                log("connecting to Wi-Fi Direct");
                final WifiP2pManager.Channel c = manager.initialize(ctx, Looper.getMainLooper(), new WifiP2pManager.ChannelListener() {
                    @Override public void onChannelDisconnected() {
                        log("Wi-Fi Direct channel lost");
                    }
                });
                log("connected to Wi-Fi Direct");
                main.post(new Runnable() {
                    @Override public void run() {
                        channel = c;
                        main.post(WATCH);
                        if (pending != null) pending.run();
                    }
                });
            }
        }, "lumacast-p2p-connect");
        connect.setDaemon(true);
        connect.start();

        Looper.loop();
    }

    private static String lastLinkError = "";

    /** Stays connected to the app; reconnects when the app restarts. */
    private static void linkLoop() {
        while (true) {
            try (Socket socket = new Socket(InetAddress.getByAddress(new byte[] {127, 0, 0, 1}), PORT)) {
                toApp = socket.getOutputStream();
                send("HELLO 1 sdk=" + Build.VERSION.SDK_INT + " supported=" + supportReason());
                reportWifiDriver();
                reportLanChip();
                BufferedReader in = new BufferedReader(new InputStreamReader(socket.getInputStream(), StandardCharsets.UTF_8));
                String line;
                while ((line = in.readLine()) != null) {
                    String[] p = line.split("\t");
                    if (p.length == 4 && p[0].equals("CONFIG")) {
                        final String name = p[1];
                        final byte[] wfd = hex(p[2]);
                        final byte[] mice = hex(p[3]);
                        main.post(new Runnable() {
                            @Override public void run() {
                                publishWhenConnected(name, wfd, mice);
                            }
                        });
                    }
                }
            } catch (Exception e) {
                // App not running (yet): nothing to advertise.
                String why = String.valueOf(e);
                if (!why.equals(lastLinkError)) log("can't reach the app: " + why);
                lastLinkError = why;
            }
            toApp = null;
            main.post(new Runnable() {
                @Override public void run() {
                    withdraw();
                }
            });
            sleep(3000);
        }
    }

    /** Tells the app the Wi-Fi driver and firmware, which Android shows only to the shell. */
    private static void reportWifiDriver() {
        Thread read = new Thread(new Runnable() {
            @Override public void run() {
                String driver = null;
                String firmware = null;
                try {
                    Process p = new ProcessBuilder("dumpsys", "wifi").redirectErrorStream(true).start();
                    try (BufferedReader r = new BufferedReader(new InputStreamReader(p.getInputStream(), StandardCharsets.UTF_8))) {
                        String line;
                        // WifiDiagnostics#dump. Reads to the end so dumpsys isn't cut off.
                        while ((line = r.readLine()) != null) {
                            line = line.trim();
                            if (line.startsWith("Driver Version is: ")) driver = line.substring(19).trim();
                            if (line.startsWith("FW Version is: ")) firmware = line.substring(15).trim();
                        }
                    }
                } catch (Exception e) {
                    log("can't read the Wi-Fi driver: " + e);
                }
                if (driver == null || driver.isEmpty() || driver.equals("null")) return;
                boolean known = firmware != null && !firmware.isEmpty() && !firmware.equals("null");
                send("WIFI\t" + clean(driver) + (known ? ", firmware " + clean(firmware) : ""));
            }
        }, "lumacast-wifi-driver");
        read.setDaemon(true);
        read.start();
    }

    /** Tells the app every LAN chip and driver from sysfs, where the device lets the shell read it. */
    private static void reportLanChip() {
        File[] interfaces = new File("/sys/class/net").listFiles();
        if (interfaces == null) return;
        for (File net : interfaces) {
            if (!net.getName().startsWith("eth")) continue;
            try {
                File device = new File(net, "device").getCanonicalFile();
                File driver = new File(device, "driver").getCanonicalFile();
                // USB adapters name themselves one level up; PCI and built-in ones have only ids.
                String chip = (firstLine(new File(device.getParentFile(), "manufacturer")) + " "
                        + firstLine(new File(device.getParentFile(), "product"))).trim();
                // Only PCI ids: other buses have files of the same name.
                if (chip.isEmpty() && new File(device, "subsystem").getCanonicalFile().getName().equals("pci")) {
                    String vendor = firstLine(new File(device, "vendor"));
                    String id = firstLine(new File(device, "device"));
                    if (!vendor.isEmpty() && !id.isEmpty()) chip = "PCI " + vendor + ":" + id;
                }
                // Without a driver link the path resolves to itself.
                String name = driver.getName().equals("driver") ? "" : driver.getName();
                if (chip.isEmpty() && name.isEmpty()) continue;
                send("LAN\t" + net.getName() + "\t" + clean(chip) + "\t" + clean(name));
            } catch (Exception e) {
                log("can't read the LAN chip: " + e);
            }
        }
    }

    private static String firstLine(File file) {
        try (BufferedReader r = new BufferedReader(new FileReader(file))) {
            String line = r.readLine();
            return line == null ? "" : line.trim();
        } catch (Exception e) {
            return "";
        }
    }

    private static String supportReason() {
        // Android 11 (API 30) made WifiP2pWfdInfo public; setWfdInfo needs CONFIGURE_WIFI_DISPLAY,
        // which publish() tries and reports. Android 13 adds vendor elements (MICE for Win+K).
        if (Build.VERSION.SDK_INT < 30) return "no:needs-android-11";
        return "yes";
    }

    private static final Runnable NOTHING = new Runnable() {
        @Override public void run() {
        }
    };

    /** WifiP2pWfdInfo.DEVICE_TYPE_PRIMARY_SINK */
    private static final int WFD_PRIMARY_SINK = 1;
    /** WifiP2pManager.MIRACAST_SINK (hidden) */
    private static final int MIRACAST_SINK = 2;

    private static volatile boolean nativeWfd = false;
    private static volatile boolean keepDiscoverable = false;

    /** Run once the Wi-Fi Direct channel exists (main thread). */
    private static Runnable pending;

    private static void publishWhenConnected(final String name, final byte[] wfd, final byte[] mice) {
        if (channel != null) {
            publish(name, wfd, mice);
            return;
        }
        stateSent = false;
        pending = new Runnable() {
            @Override public void run() {
                pending = null;
                publish(name, wfd, mice);
            }
        };
        main.postDelayed(new Runnable() {
            @Override public void run() {
                if (channel == null && !stateSent) {
                    log("Wi-Fi Direct never answered");
                    send("STATE unsupported Android's Wi-Fi Direct doesn't start on this device, so phones can't connect to it");
                }
            }
        }, 20000);
    }

    private static void publish(final String name, final byte[] wfdSubelements, final byte[] miceExtension) {
        stateSent = false;
        // Android doesn't answer at all while its Wi-Fi Direct can't start, so the app would wait forever.
        main.postDelayed(new Runnable() {
            @Override public void run() {
                if (stateSent) return;
                log("no answer from Wi-Fi Direct after 20 s");
                send("STATE unsupported Android's Wi-Fi Direct doesn't start on this device, so phones can't connect to it");
            }
        }, 20000);
        setDeviceName(name);
        // 1. Announce as a Miracast sink the way Android's own receivers do (phones need this).
        setWfdInfo(true, new Runnable() {
            @Override public void run() {
                // 2. Android 13+: add the MICE extension for Win+K (and the WFD IE if 1. failed).
                if (Build.VERSION.SDK_INT >= 33 && vendorElementsSupported()) {
                    publishVendorElements(name, wfdSubelements, miceExtension);
                } else if (nativeWfd) {
                    // 3. Android 11/12: stay discoverable; Windows falls back to Wi-Fi Direct.
                    stayDiscoverable(name);
                } else if (Build.VERSION.SDK_INT >= 33) {
                    send("STATE error its Wi-Fi driver doesn't allow extra Wi-Fi Direct data");
                } else {
                    log("no CONFIGURE_WIFI_DISPLAY for adb shell on this Android version");
                    send("STATE unsupported Android refused to let the helper announce a Miracast receiver (adb has no CONFIGURE_WIFI_DISPLAY here)");
                }
            }
        });
    }

    private static boolean vendorElementsSupported() {
        try {
            return manager.isSetVendorElementsSupported();
        } catch (Throwable t) {
            return false;
        }
    }

    /** Hidden/system API: WifiP2pManager#setWfdInfo with a primary-sink WifiP2pWfdInfo. */
    private static void setWfdInfo(final boolean enabled, final Runnable then) {
        try {
            WifiP2pWfdInfo info = new WifiP2pWfdInfo();
            WifiP2pWfdInfo.class.getMethod("setEnabled", boolean.class).invoke(info, enabled);
            WifiP2pWfdInfo.class.getMethod("setDeviceType", int.class).invoke(info, WFD_PRIMARY_SINK);
            WifiP2pWfdInfo.class.getMethod("setSessionAvailable", boolean.class).invoke(info, true);
            WifiP2pWfdInfo.class.getMethod("setControlPort", int.class).invoke(info, 7236);
            WifiP2pWfdInfo.class.getMethod("setMaxThroughput", int.class).invoke(info, 50);
            Method m = WifiP2pManager.class.getMethod("setWfdInfo",
                    WifiP2pManager.Channel.class, WifiP2pWfdInfo.class, WifiP2pManager.ActionListener.class);
            m.invoke(manager, channel, info, new WifiP2pManager.ActionListener() {
                @Override public void onSuccess() {
                    log("Wi-Fi Display info " + (enabled ? "on" : "off") + ": ok");
                    nativeWfd = enabled;
                    if (enabled) setMiracastMode();
                    if (then != null) then.run();
                }
                @Override public void onFailure(int reason) {
                    log("Wi-Fi Display info failed (" + reason + "): adb shell lacks CONFIGURE_WIFI_DISPLAY?");
                    if (enabled) nativeWfd = false;
                    if (then != null) then.run();
                }
            });
        } catch (Throwable t) {
            log("Wi-Fi Display info unavailable: " + t);
            nativeWfd = false;
            if (then != null) then.run();
        }
    }

    /** Hidden API: tells the Wi-Fi driver this device is a Miracast sink. Best effort. */
    private static void setMiracastMode() {
        try {
            WifiP2pManager.class.getMethod("setMiracastMode", int.class).invoke(manager, MIRACAST_SINK);
            log("Miracast sink mode: ok");
        } catch (Throwable t) {
            log("Miracast sink mode unavailable: " + t);
        }
    }

    private static void publishVendorElements(final String name, byte[] wfdSubelements, byte[] miceExtension) {
        // Wi-Fi Display IE: WFA OUI 50:6F:9A, type 0x0A, then the subelements.
        byte[] wfdIe = concat(new byte[] {0x50, 0x6F, (byte) 0x9A, 0x0A}, wfdSubelements);
        // WSC IE (Microsoft OUI 00:50:F2, type 4) with one Vendor Extension attribute (0x1049).
        // Receivers concatenate WSC IEs, so this extends the WSC data Android already sends.
        byte[] attr = concat(new byte[] {0x10, 0x49, (byte) (miceExtension.length >> 8), (byte) miceExtension.length}, miceExtension);
        byte[] wscIe = concat(new byte[] {0x00, 0x50, (byte) 0xF2, 0x04}, attr);

        List<ScanResult.InformationElement> elements = new ArrayList<>();
        // With native Wi-Fi Display info Android already sends the WFD IE; don't send it twice.
        if (!nativeWfd) elements.add(new ScanResult.InformationElement(EID_VENDOR_SPECIFIC, 0, wfdIe));
        elements.add(new ScanResult.InformationElement(EID_VENDOR_SPECIFIC, 0, wscIe));
        try {
            final Runnable reportOk = new Runnable() {
                @Override public void run() {
                    send("STATE ok " + name);
                }
            };
            manager.setVendorElements(channel, elements, listener("vendor elements", new Runnable() {
                @Override public void run() {
                    manager.startListening(channel, listener("listening", reportOk));
                }
            }));
        } catch (Throwable t) {
            send("STATE error " + t.getClass().getSimpleName() + ": " + t.getMessage());
        }
    }

    /** Android 11/12: keep the radio answering searches (hidden listen(), else repeated discovery). */
    private static void stayDiscoverable(final String name) {
        keepDiscoverable = true;
        try {
            Method listen = WifiP2pManager.class.getMethod("listen",
                    WifiP2pManager.Channel.class, boolean.class, WifiP2pManager.ActionListener.class);
            listen.invoke(manager, channel, true, new WifiP2pManager.ActionListener() {
                @Override public void onSuccess() {
                    log("listening: ok");
                    send("STATE ok " + name);
                }
                @Override public void onFailure(int reason) {
                    log("listen failed (" + reason + "), searching instead");
                    main.post(DISCOVER);
                    send("STATE ok " + name);
                }
            });
        } catch (Throwable t) {
            log("listen unavailable (" + t + "), searching instead");
            main.post(DISCOVER);
            send("STATE ok " + name);
        }
    }

    /** Peer discovery also answers searches; Android stops it after about two minutes. */
    private static final Runnable DISCOVER = new Runnable() {
        @Override public void run() {
            if (!keepDiscoverable) return;
            if (!groupHandled) {
                manager.discoverPeers(channel, new WifiP2pManager.ActionListener() {
                    @Override public void onSuccess() {
                    }
                    @Override public void onFailure(int reason) {
                        log("discovery failed (" + reason + ")");
                    }
                });
            }
            main.postDelayed(DISCOVER, 60000);
        }
    };

    private static void withdraw() {
        pending = null;
        if (channel == null) return;
        keepDiscoverable = false;
        main.removeCallbacks(DISCOVER);
        if (nativeWfd) setWfdInfo(false, null);
        if (Build.VERSION.SDK_INT < 33) return;
        try {
            manager.setVendorElements(channel, Collections.emptyList(), null);
            manager.stopListening(channel, null);
        } catch (Throwable ignored) {
        }
    }
    /** Hidden API (NETWORK_SETTINGS / OVERRIDE_WIFI_CONFIG): the name Windows shows. */
    private static void setDeviceName(String name) {
        try {
            Method m = WifiP2pManager.class.getMethod("setDeviceName",
                    WifiP2pManager.Channel.class, String.class, WifiP2pManager.ActionListener.class);
            m.invoke(manager, channel, name, new WifiP2pManager.ActionListener() {
                // Best effort: the announce step that follows reports whether it worked.
                @Override public void onSuccess() { log("device name: ok"); }
                @Override public void onFailure(int reason) { log("device name failed: " + reason); }
            });
        } catch (Throwable t) {
            log("can't set the Wi-Fi Direct name: " + t);
        }
    }

    private static WifiP2pManager.ActionListener listener(final String what, final Runnable then) {
        return new WifiP2pManager.ActionListener() {
            @Override public void onSuccess() {
                log(what + ": ok");
                then.run();
            }
            @Override public void onFailure(int reason) {
                String why = reason == WifiP2pManager.P2P_UNSUPPORTED ? "Wi-Fi Direct unsupported"
                        : reason == WifiP2pManager.BUSY ? "Wi-Fi Direct busy"
                        : reason == WifiP2pManager.NO_SERVICE_REQUESTS ? "no service requests"
                        : "error " + reason + " (is Wi-Fi switched on?)";
                log(what + " failed: " + why);
                send("STATE error " + what + ": " + why);
            }
        };
    }

    // ------------------------------------------------------------ phones (Wi-Fi Direct)

    private static volatile boolean groupHandled = false;

    /** Checks every second whether a phone formed a Wi-Fi Direct group with the TV. */
    private static final Runnable WATCH = new Runnable() {
        @Override public void run() {
            try {
                watchGroup();
            } catch (Throwable t) {
                log("group check failed: " + t);
            }
            main.postDelayed(WATCH, 1000);
        }
    };

    private static void watchGroup() {
        manager.requestConnectionInfo(channel, new WifiP2pManager.ConnectionInfoListener() {
            @Override public void onConnectionInfoAvailable(final WifiP2pInfo info) {
                if (info == null || !info.groupFormed) {
                    if (groupHandled) log("Wi-Fi Direct group ended");
                    groupHandled = false;
                    return;
                }
                if (groupHandled) return;
                groupHandled = true;
                manager.requestGroupInfo(channel, new WifiP2pManager.GroupInfoListener() {
                    @Override public void onGroupInfoAvailable(final WifiP2pGroup group) {
                        onGroup(info, group);
                    }
                });
            }
        });
    }

    private static void onGroup(final WifiP2pInfo info, final WifiP2pGroup group) {
        if (group == null) {
            groupHandled = false;
            return;
        }
        WifiP2pDevice peer = null;
        if (info.isGroupOwner) {
            for (WifiP2pDevice d : group.getClientList()) {
                peer = d;
                break;
            }
        } else {
            peer = group.getOwner();
        }
        if (peer == null) {
            groupHandled = false;
            return;
        }
        final WifiP2pDevice phone = peer;
        final int port = rtspPort(phone);
        final String name = phone.deviceName == null || phone.deviceName.isEmpty() ? "Phone" : phone.deviceName;
        log("group with " + name + " (TV is " + (info.isGroupOwner ? "group owner" : "client") + ", RTSP port " + port + ")");
        if (!info.isGroupOwner && info.groupOwnerAddress != null) {
            send("PEER\t" + clean(name) + "\t" + info.groupOwnerAddress.getHostAddress() + "\t" + port);
            return;
        }
        // The TV owns the group: the phone gets its address from the TV's DHCP server.
        final String iface = group.getInterface();
        Thread find = new Thread(new Runnable() {
            @Override public void run() {
                for (int i = 0; i < 30; i++) {
                    String ip = peerAddress(phone, iface);
                    if (ip != null) {
                        send("PEER\t" + clean(name) + "\t" + ip + "\t" + port);
                        return;
                    }
                    sleep(500);
                }
                log("no address for " + name + " on " + iface);
                send("STATE error the phone connected but got no address");
            }
        }, "lumacast-peer");
        find.setDaemon(true);
        find.start();
    }

    private static int rtspPort(WifiP2pDevice device) {
        try {
            WifiP2pWfdInfo wfd = device.getWfdInfo();
            if (wfd != null && wfd.getControlPort() > 0) return wfd.getControlPort();
        } catch (Throwable ignored) {
        }
        return 7236;
    }

    /** The phone's IPv4 address on the group interface. */
    private static String peerAddress(WifiP2pDevice device, String iface) {
        if (Build.VERSION.SDK_INT >= 34) {
            try {
                // WifiP2pDevice#getIpAddress (API 34); reflection keeps the build on android-34.jar stubs.
                InetAddress a = (InetAddress) WifiP2pDevice.class.getMethod("getIpAddress").invoke(device);
                if (a != null) return a.getHostAddress();
            } catch (Throwable ignored) {
            }
        }
        // IP address, HW type, flags, HW address, mask, device; flags 0x2 = complete.
        try (BufferedReader r = new BufferedReader(new FileReader("/proc/net/arp"))) {
            String line = r.readLine();
            while ((line = r.readLine()) != null) {
                String[] f = line.trim().split("\\s+");
                if (f.length >= 6 && f[5].equals(iface) && !f[2].equals("0x0")) return f[0];
            }
        } catch (Exception ignored) {
        }
        try {
            Process p = new ProcessBuilder("ip", "neigh", "show", "dev", iface).redirectErrorStream(true).start();
            BufferedReader r = new BufferedReader(new InputStreamReader(p.getInputStream(), StandardCharsets.UTF_8));
            String line;
            while ((line = r.readLine()) != null) {
                String[] f = line.trim().split("\\s+");
                if (f.length > 0 && f[0].indexOf('.') > 0 && !line.contains("FAILED")) return f[0];
            }
        } catch (Exception ignored) {
        }
        return null;
    }

    private static String clean(String s) {
        return s.replace('\t', ' ').replace('\n', ' ');
    }

    /** Set once the app has been told how announcing went. */
    private static volatile boolean stateSent = false;

    private static synchronized void send(String line) {
        if (line.startsWith("STATE ")) stateSent = true;
        OutputStream out = toApp;
        if (out == null) return;
        try {
            out.write((line.replace('\n', ' ') + "\n").getBytes(StandardCharsets.UTF_8));
            out.flush();
        } catch (Exception ignored) {
        }
    }

    private static byte[] hex(String s) {
        byte[] out = new byte[s.length() / 2];
        for (int i = 0; i < out.length; i++) {
            out[i] = (byte) Integer.parseInt(s.substring(2 * i, 2 * i + 2), 16);
        }
        return out;
    }

    private static byte[] concat(byte[] a, byte[] b) {
        byte[] out = new byte[a.length + b.length];
        System.arraycopy(a, 0, out, 0, a.length);
        System.arraycopy(b, 0, out, a.length, b.length);
        return out;
    }

    private static void sleep(long ms) {
        try {
            Thread.sleep(ms);
        } catch (InterruptedException ignored) {
        }
    }

    private static void log(String msg) {
        System.out.println("lumacast-helper: " + msg);
    }
}
