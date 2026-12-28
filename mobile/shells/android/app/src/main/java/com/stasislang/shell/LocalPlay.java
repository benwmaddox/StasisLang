package com.stasislang.shell;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.os.Build;
import android.os.PersistableBundle;
import android.text.InputFilter;
import android.text.InputType;
import android.view.View;
import android.view.WindowManager;
import android.view.inputmethod.EditorInfo;
import android.widget.ArrayAdapter;
import android.widget.EditText;
import android.widget.Toast;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.SocketException;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.UUID;

/** Activity-scoped chooser for games which explicitly request local play. */
public final class LocalPlay {
    public interface Request { int submit(int role, String invite); }
    public interface HostRequest { int submit(int bindIpv4); }
    private static final int STOP = 0, HOST = 1, JOIN = 2;
    private static final String TYPE = "_stasis._tcp";
    private final Activity activity;
    private final Request request;
    private final HostRequest hostRequest;
    private final NsdManager nsd;
    private AlertDialog dialog;
    private Browser browser;
    private NsdManager.RegistrationListener registration;
    private boolean active;
    private boolean openOnResume;
    private int hostPort;
    private String serviceName;

    public LocalPlay(Activity activity, Request request, HostRequest hostRequest) {
        this.activity = activity;
        this.request = request;
        this.hostRequest = hostRequest;
        nsd = activity.getSystemService(NsdManager.class);
    }

    public void resume() {
        active = true;
        advertise();
        if (openOnResume) {
            openOnResume = false;
            choose();
        }
    }

    public void pause() {
        active = false;
        closeDialog();
        unpublish();
    }

    public void event(int role, int status, String invite) {
        if (role == -1) {
            if (active) choose();
            else openOnResume = true;
            return;
        }
        if (status != 0 || role != HOST) {
            unpublish();
            hostPort = 0;
            serviceName = null;
        }
        if (status != 0) {
            notice("Could not start local play. Check Wi-Fi and try again.");
        } else if (role == HOST) {
            if (invite == null || LocalInvite.validate(null, invite) == null) {
                submit(STOP, null);
                notice("No private Wi-Fi address available.");
                return;
            }
            String endpoint = invite.substring(0, invite.indexOf('#'));
            int port = LocalInvite.port(endpoint);
            if (hostPort != port) {
                unpublish();
                hostPort = port;
                serviceName = "Stasis " + UUID.randomUUID().toString().substring(0, 6);
            }
            advertise();
            if (active) hostCard(endpoint, invite);
        } else {
            notice(role == JOIN ? "Connecting to host…" : "Local play stopped.");
        }
    }

    private void notice(String message) {
        if (active) Toast.makeText(activity, message, Toast.LENGTH_LONG).show();
    }

    private void submit(int role, String invite) {
        closeDialog(); // Restore SDL focus before the game thread processes this request.
        if (request.submit(role, invite) != 0) notice("Local play is busy. Try again.");
    }

    private void closeDialog() {
        if (browser != null) {
            browser.stop();
            browser = null;
        }
        if (dialog != null) {
            dialog.dismiss();
            dialog = null;
        }
    }

    private void show(AlertDialog next) {
        closeDialog();
        dialog = next;
        next.getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        next.setOnDismissListener(ignored -> {
            if (dialog == next) {
                dialog = null;
                closeDialog();
            }
        });
        next.show();
    }

    public void choose() {
        if (!active) return;
        show(new AlertDialog.Builder(activity)
                .setTitle("Play together on trusted Wi-Fi")
                .setItems(new String[] {hostPort == 0 ? "Host" : "Show my invite",
                        "Join another host", "Stop local play"}, (d, item) -> {
                    if (item == 0 && hostPort == 0) chooseHostAddress();
                    else if (item == 1) browse();
                    else submit(item == 0 ? HOST : STOP, null);
                })
                .setNegativeButton("Cancel", null).create());
    }

    private void chooseHostAddress() {
        LocalHostAddresses addresses;
        try {
            addresses = LocalHostAddresses.available();
        } catch (SocketException | RuntimeException unavailable) {
            notice("Could not read local addresses. Check Wi-Fi and try again.");
            return;
        }
        if (addresses.choices.isEmpty()) {
            notice("No private IPv4 address available. Connect to Wi-Fi and try again.");
        } else if (addresses.choices.size() == 1) {
            startHost(addresses.choices.firstKey());
        } else {
            Integer[] ips = addresses.choices.keySet().toArray(new Integer[0]);
            String[] labels = addresses.choices.values().toArray(new String[0]);
            show(new AlertDialog.Builder(activity)
                    .setTitle("Choose the address on your shared Wi-Fi")
                    .setItems(labels, (dialog, index) -> startHost(ips[index]))
                    .setNegativeButton("Cancel", null).create());
        }
    }

    private void startHost(int bindIpv4) {
        closeDialog();
        if (hostRequest.submit(bindIpv4) != 0) notice("Local play is busy. Try again.");
    }

    private void hostCard(String endpoint, String invite) {
        show(new AlertDialog.Builder(activity).setTitle("Hosting as " + serviceName)
                .setMessage(endpoint + "\n\nOnly share your private invite with the other player. "
                        + "The game connection is unencrypted.")
                .setPositiveButton("Copy invite", (d, i) -> {
                    ClipData clip = ClipData.newPlainText("Private invite", invite);
                    PersistableBundle extras = new PersistableBundle();
                    extras.putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true);
                    clip.getDescription().setExtras(extras);
                    activity.getSystemService(ClipboardManager.class).setPrimaryClip(clip);
                    notice("Private invite copied.");
                })
                .setNeutralButton("Show key", (d, i) -> show(new AlertDialog.Builder(activity)
                        .setTitle("Private key for " + endpoint)
                        .setMessage(invite.substring(invite.indexOf('=') + 1))
                        .setPositiveButton("Done", null).create()))
                .setNegativeButton("Done", null).create());
    }

    private void prompt(String endpoint) {
        EditText input = new EditText(activity);
        input.setSingleLine();
        input.setSaveEnabled(false);
        input.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
        input.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        input.setImeOptions(EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING | EditorInfo.IME_ACTION_DONE);
        input.setFilters(new InputFilter[] {new InputFilter.LengthFilter(256)});
        input.setHint(endpoint == null ? "Private invite URL" : "Private key or invite URL");
        AlertDialog join = new AlertDialog.Builder(activity).setTitle("Join on Wi-Fi")
                .setMessage((endpoint == null ? "Paste the full invite from your host."
                        : "Check this address with your host before entering the key.\n" + endpoint)
                        + "\nUse trusted Wi-Fi only. The connection is unencrypted.")
                .setView(input).setPositiveButton("Join", null)
                .setNegativeButton("Cancel", null).create();
        show(join);
        join.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener(v -> {
            String url = LocalInvite.validate(endpoint, input.getText().toString());
            if (url == null) {
                input.setError("Check the private invite and host address.");
                return;
            }
            input.getText().clear();
            submit(JOIN, url);
        });
    }

    private void advertise() {
        if (!active || hostPort == 0 || registration != null || nsd == null) return;
        NsdServiceInfo info = new NsdServiceInfo();
        info.setServiceType(TYPE);
        info.setServiceName(serviceName);
        info.setPort(hostPort);
        registration = new NsdManager.RegistrationListener() {
            public void onServiceRegistered(NsdServiceInfo s) {
                activity.runOnUiThread(() -> {
                    if (registration == this) serviceName = s.getServiceName();
                });
            }
            public void onServiceUnregistered(NsdServiceInfo s) {}
            public void onUnregistrationFailed(NsdServiceInfo s, int code) {}
            public void onRegistrationFailed(NsdServiceInfo s, int code) {
                activity.runOnUiThread(() -> {
                    if (registration != this) return;
                    registration = null;
                    notice("Discovery unavailable. Share the full invite.");
                });
            }
        };
        try {
            nsd.registerService(info, NsdManager.PROTOCOL_DNS_SD, registration);
        } catch (RuntimeException unavailable) {
            registration = null;
            notice("Discovery unavailable. Share the full invite.");
        }
    }

    private void unpublish() {
        if (registration == null) return;
        try {
            nsd.unregisterService(registration);
        } catch (RuntimeException unavailable) {
            // The registration may have failed before its callback arrived.
        }
        registration = null;
    }

    private void browse() {
        Browser next = new Browser();
        show(new AlertDialog.Builder(activity).setTitle("Nearby hosts")
                .setAdapter(next.rows, (d, index) -> next.select(index))
                .setPositiveButton("Enter invite", (d, i) -> prompt(null))
                .setNegativeButton("Cancel", null).create());
        browser = next;
        if (nsd == null) next.failed();
        else try {
            nsd.discoverServices(TYPE, NsdManager.PROTOCOL_DNS_SD, next);
        } catch (RuntimeException unavailable) {
            next.failed();
        }
    }

    // Resolve only the selected service. Older Android versions allow one resolution at a time.
    private final class Browser implements NsdManager.DiscoveryListener {
        final ArrayAdapter<String> rows = new ArrayAdapter<>(activity,
                android.R.layout.simple_list_item_1);
        final Map<String, NsdServiceInfo> services = new LinkedHashMap<>();

        void failed() {
            if (browser != this) return;
            browser = null;
            notice("Discovery unavailable. Enter the full invite.");
            prompt(null);
        }

        void stop() {
            try {
                nsd.stopServiceDiscovery(this);
            } catch (RuntimeException unavailable) {
                // Discovery may have already stopped.
            }
        }

        public void onDiscoveryStarted(String type) {}
        public void onDiscoveryStopped(String type) {}
        public void onStartDiscoveryFailed(String type, int code) {
            activity.runOnUiThread(this::failed);
        }
        public void onStopDiscoveryFailed(String type, int code) {}
        public void onServiceFound(NsdServiceInfo info) {
            activity.runOnUiThread(() -> {
                String name = info.getServiceName();
                if (browser != this || name == null || !name.matches("Stasis [a-zA-Z0-9 -]{1,40}")
                        || services.size() >= 32) return;
                if (services.put(name, info) == null) rows.add(name);
            });
        }
        public void onServiceLost(NsdServiceInfo info) {
            activity.runOnUiThread(() -> {
                if (browser == this && services.remove(info.getServiceName()) != null) {
                    rows.remove(info.getServiceName());
                }
            });
        }

        @SuppressWarnings("deprecation") // resolveService and getHost support API 26 through 33.
        void select(int index) {
            NsdServiceInfo selected = services.get(rows.getItem(index));
            AlertDialog waiting = new AlertDialog.Builder(activity).setTitle("Finding host…")
                    .setPositiveButton("Enter invite", (d, i) -> prompt(null))
                    .setNegativeButton("Cancel", null).create();
            show(waiting);
            NsdManager.ResolveListener listener = new NsdManager.ResolveListener() {
                public void onResolveFailed(NsdServiceInfo info, int code) {
                    activity.runOnUiThread(() -> {
                        if (dialog == waiting) prompt(null);
                    });
                }
                public void onServiceResolved(NsdServiceInfo info) {
                    activity.runOnUiThread(() -> {
                        if (dialog != waiting) return;
                        Iterable<InetAddress> addresses = Build.VERSION.SDK_INT >= 34
                                ? info.getHostAddresses() : Collections.singletonList(info.getHost());
                        for (InetAddress address : addresses) {
                            if (!(address instanceof Inet4Address)) continue;
                            String endpoint = "http://" + address.getHostAddress()
                                    + ":" + info.getPort() + "/";
                            if (LocalInvite.port(endpoint) > 0) {
                                prompt(endpoint);
                                return;
                            }
                        }
                        notice("No private IPv4 address found. Enter the full invite.");
                        prompt(null);
                    });
                }
            };
            try {
                nsd.resolveService(selected, listener);
            } catch (RuntimeException unavailable) {
                prompt(null);
            }
        }
    }
}
