package io.github.traymixer.remote;

import android.Manifest;
import android.animation.ObjectAnimator;
import android.animation.PropertyValuesHolder;
import android.animation.StateListAnimator;
import android.animation.ValueAnimator;
import android.app.Activity;
import android.app.AlertDialog;
import android.app.Dialog;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.res.ColorStateList;
import android.content.res.Configuration;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.InsetDrawable;
import android.graphics.drawable.LayerDrawable;
import android.graphics.drawable.RippleDrawable;
import android.os.Build;
import android.os.Bundle;
import android.os.SystemClock;
import android.text.InputType;
import android.text.TextUtils;
import android.view.Gravity;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.animation.PathInterpolator;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageButton;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.SeekBar;
import android.widget.TextView;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.Locale;

public final class MainActivity extends Activity {
    private static final int MATCH = LinearLayout.LayoutParams.MATCH_PARENT;
    private static final int WRAP = LinearLayout.LayoutParams.WRAP_CONTENT;
    private static final Typeface SANS = Typeface.create("sans-serif", Typeface.NORMAL);
    private static final Typeface MEDIUM = Typeface.create("sans-serif-medium", Typeface.NORMAL);
    private static final Typeface MONO = Typeface.MONOSPACE;
    private static final PathInterpolator EASE_OUT = new PathInterpolator(.23f, 1, .32f, 1);
    private static final String THEME = "theme";
    private static final String[] THEMES = { "Системная", "Светлая", "Тёмная" };

    private int background, surface, ink, muted, line, accent, tint, primary, onPrimary;
    private TextView status, statusDot, trackName, artist, time, duration, volumeValue, volumeUnavailable, brightnessUnavailable;
    private Button connectionButton, mute;
    private ImageButton previous, play, next;
    private LinearLayout intro, controls, mediaControls, timeline, brightnessRows, volumeControls;
    private Slider position, volume;
    private final ArrayList<DisplayRow> displays = new ArrayList<>();
    private boolean running;
    private Dialog pairingDialog;
    private RemoteConnection.PairingAttempt pairingAttempt;
    private boolean codeConfirmed;
    private String approvedPairing;
    private long trackDuration;
    private String pendingCode;

    @Override protected void attachBaseContext(Context base) {
        int mode = base.getSharedPreferences(THEME, MODE_PRIVATE).getInt(THEME, 0);
        if (mode != 0) {
            Configuration override = new Configuration();
            override.uiMode = (base.getResources().getConfiguration().uiMode & ~Configuration.UI_MODE_NIGHT_MASK)
                | (mode == 1 ? Configuration.UI_MODE_NIGHT_NO : Configuration.UI_MODE_NIGHT_YES);
            base = base.createConfigurationContext(override);
        }
        super.attachBaseContext(base);
    }

    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        if (saved != null) pendingCode = saved.getString("pendingCode");
        applyColors();
        ScrollView scroll = new ScrollView(this);
        scroll.setBackgroundColor(background);
        scroll.setFillViewport(true);
        if (Build.VERSION.SDK_INT >= 30) {
            getWindow().setDecorFitsSystemWindows(false);
            int lightBars = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
            scroll.setOnApplyWindowInsetsListener((view, insets) -> {
                var bars = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                WindowInsetsController controller = view.getWindowInsetsController();
                if (controller != null) controller.setSystemBarsAppearance(isDark() ? 0 : lightBars, lightBars);
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom);
                return insets;
            });
        } else {
            getWindow().setStatusBarColor(background);
            getWindow().setNavigationBarColor(background);
            getWindow().getDecorView().setSystemUiVisibility(isDark() ? 0 :
                View.SYSTEM_UI_FLAG_LIGHT_STATUS_BAR | View.SYSTEM_UI_FLAG_LIGHT_NAVIGATION_BAR);
        }
        FrameLayout column = new FrameLayout(this) {
            @Override protected void onMeasure(int widthSpec, int heightSpec) {
                super.onMeasure(MeasureSpec.makeMeasureSpec(Math.min(MeasureSpec.getSize(widthSpec), dp(520)),
                    MeasureSpec.EXACTLY), heightSpec);
            }
        };
        scroll.addView(column, new FrameLayout.LayoutParams(MATCH, WRAP, Gravity.TOP | Gravity.CENTER_HORIZONTAL));
        LinearLayout content = vertical();
        content.setPadding(dp(16), dp(20), dp(16), dp(24));
        column.addView(content, new FrameLayout.LayoutParams(MATCH, WRAP));
        setContentView(scroll);

        LinearLayout appBar = row();
        ImageView mark = new ImageView(this);
        mark.setImageResource(R.drawable.traymixer_mark);
        mark.setScaleType(ImageView.ScaleType.FIT_CENTER);
        mark.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        appBar.addView(mark, new LinearLayout.LayoutParams(dp(40), dp(40)));
        TextView heading = label("TrayMixer", 23, ink, MEDIUM);
        heading.setLetterSpacing(-0.025f);
        markHeading(heading);
        LinearLayout.LayoutParams titleSize = new LinearLayout.LayoutParams(0, WRAP, 1);
        titleSize.leftMargin = dp(12);
        appBar.addView(heading, titleSize);
        ImageButton theme = icon(R.drawable.ic_theme, "Тема оформления", false);
        theme.setOnClickListener(v -> showThemeDialog());
        appBar.addView(theme, new LinearLayout.LayoutParams(dp(48), dp(48)));
        content.addView(appBar);
        LinearLayout connection = row();
        connection.setPadding(dp(12), dp(9), dp(12), dp(9));
        connection.setBackground(shape(surface, 8, true));
        statusDot = label("", 12, accent, MEDIUM);
        connection.addView(statusDot, new LinearLayout.LayoutParams(dp(8), dp(8)));
        status = label("", 14, muted, MEDIUM);
        LinearLayout.LayoutParams statusSize = new LinearLayout.LayoutParams(0, WRAP, 1);
        statusSize.leftMargin = dp(9);
        connection.addView(status, statusSize);
        status.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        add(content, connection, 12);

        intro = card();
        TextView introTitle = label("Подключите компьютер", 21, ink, MEDIUM);
        markHeading(introTitle);
        intro.addView(introTitle);
        add(intro, label("На ПК откройте «Пульт Android» в меню TrayMixer и включите его. Телефон и ПК должны быть в одной сети.",
            15, muted, SANS), 10);
        add(content, intro, 16);

        controls = vertical();
        add(content, controls, 16);
        createMedia();
        createLevels();

        connectionButton = button("", false);
        connectionButton.setOnClickListener(v -> showConnectionDialog());
        add(content, connectionButton, 14);
    }

    private void applyColors() {
        boolean dark = isDark();
        background = color(dark ? "#202020" : "#f3f3f3");
        surface = color(dark ? "#292929" : "#fbfbfb");
        ink = color(dark ? "#f6f6f6" : "#1b1b1b");
        muted = color(dark ? "#bcbcbc" : "#595959");
        line = color(dark ? "#393939" : "#dadada");
        accent = color(dark ? "#4cc2ff" : "#005fb8");
        tint = color(dark ? "#363636" : "#f2f2f2");
        primary = accent;
        onPrimary = color(dark ? "#10202a" : "#ffffff");
    }

    private void showThemeDialog() {
        var preferences = getSharedPreferences(THEME, MODE_PRIVATE);
        int current = preferences.getInt(THEME, 0);
        new AlertDialog.Builder(this).setTitle("Оформление")
            .setSingleChoiceItems(THEMES, current, (dialog, selected) -> {
                dialog.dismiss();
                if (selected == current) return;
                preferences.edit().putInt(THEME, selected).apply();
                recreate();
            }).setNegativeButton("Отмена", null).show();
    }

    private boolean isDark() {
        return (getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK)
            == Configuration.UI_MODE_NIGHT_YES;
    }

    private void createMedia() {
        LinearLayout card = card();
        boolean stacked = getResources().getConfiguration().screenWidthDp < 360 ||
            getResources().getConfiguration().fontScale > 1.25f;
        LinearLayout transport = stacked ? vertical() : row();
        LinearLayout metadata = vertical();
        trackName = label("", 17, ink, MEDIUM);
        markHeading(trackName);
        trackName.setMaxLines(2);
        trackName.setEllipsize(TextUtils.TruncateAt.END);
        metadata.addView(trackName);
        artist = label("", 14, muted, SANS);
        artist.setMaxLines(2);
        artist.setEllipsize(TextUtils.TruncateAt.END);
        add(metadata, artist, 3);
        if (stacked) transport.addView(metadata);
        else transport.addView(metadata, new LinearLayout.LayoutParams(0, WRAP, 1));

        mediaControls = row();
        mediaControls.setGravity(Gravity.END | Gravity.CENTER_VERTICAL);
        previous = icon(R.drawable.ic_previous, "Предыдущий трек", false);
        play = icon(R.drawable.ic_play, "Играть", false);
        play.setImageTintList(ColorStateList.valueOf(accent));
        next = icon(R.drawable.ic_next, "Следующий трек", false);
        previous.setOnClickListener(v -> RemoteService.command("previous", null, 0));
        play.setOnClickListener(v -> RemoteService.command("toggle", null, 0));
        next.setOnClickListener(v -> RemoteService.command("next", null, 0));
        for (ImageButton button : new ImageButton[] {previous, play, next}) {
            button.setBackground(ripple(Color.TRANSPARENT, 6, false));
            mediaControls.addView(button, new LinearLayout.LayoutParams(dp(48), dp(48)));
        }
        if (stacked) add(transport, mediaControls, 6);
        else {
            LinearLayout.LayoutParams actionParams = new LinearLayout.LayoutParams(WRAP, WRAP);
            actionParams.setMarginStart(dp(6));
            transport.addView(mediaControls, actionParams);
        }
        card.addView(transport);

        timeline = vertical();
        position = new Slider("Позиция воспроизведения", 1000, false, value ->
            RemoteService.command("seek", null, Math.round(value / 1000.0 * trackDuration)));
        position.preview = value -> time.setText(formatTime(Math.round(value / 1000.0 * trackDuration)));
        timeline.addView(position.view, new LinearLayout.LayoutParams(MATCH, dp(48)));
        LinearLayout times = row();
        time = label("", 12, muted, MONO);
        duration = label("", 12, muted, MONO);
        times.addView(time, new LinearLayout.LayoutParams(0, WRAP, 1));
        times.addView(duration);
        timeline.addView(times);
        add(card, timeline, 4);
        add(controls, card, 0);
    }

    private void createLevels() {
        LinearLayout card = card();
        LinearLayout header = row();
        TextView title = label("Громкость", 17, ink, MEDIUM);
        markHeading(title);
        header.addView(title, new LinearLayout.LayoutParams(0, WRAP, 1));
        volumeValue = label("", 15, ink, MONO);
        header.addView(volumeValue);
        card.addView(header);
        volumeUnavailable = label("Нет устройства вывода", 14, muted, SANS);
        add(card, volumeUnavailable, 6);
        volumeControls = vertical();
        volume = new Slider("Громкость ПК", 100, true, value -> RemoteService.level("volume", null, value));
        volume.preview = value -> volumeValue.setText(getString(R.string.percent_value, value));
        volumeControls.addView(volume.view, new LinearLayout.LayoutParams(MATCH, dp(48)));
        mute = button("", false);
        mute.setOnClickListener(v -> RemoteService.command("mute", null, 0));
        volumeControls.addView(mute, new LinearLayout.LayoutParams(MATCH, WRAP));
        card.addView(volumeControls);
        add(controls, card, 12);

        LinearLayout brightnessCard = card();
        TextView brightness = label("Яркость", 17, ink, MEDIUM);
        markHeading(brightness);
        brightnessCard.addView(brightness);
        brightnessUnavailable = label("Нет экранов с управляемой яркостью", 14, muted, SANS);
        add(brightnessCard, brightnessUnavailable, 6);
        brightnessRows = vertical();
        brightnessCard.addView(brightnessRows);
        add(controls, brightnessCard, 12);
    }

    @Override protected void onStart() {
        super.onStart();
        RemoteService.observe(this::render);
    }

    @Override protected void onStop() {
        RemoteService.observe(null);
        super.onStop();
    }

    @Override protected void onDestroy() {
        if (pairingDialog != null) pairingDialog.dismiss();
        cancelPairing();
        super.onDestroy();
    }

    private void render(JSONObject state, String statusMessage, boolean serviceRunning) {
        running = serviceRunning;
        boolean connected = state != null;
        if (!Boolean.valueOf(connected).equals(statusDot.getTag())) {
            statusDot.setTag(connected);
            statusDot.setBackground(shape(connected ? accent : muted, 4, false));
        }
        updateText(status, connected ? state.optString("pc") + " · На связи"
            : serviceRunning ? statusMessage : "Нет подключения");
        boolean reveal = connected && controls.getVisibility() != View.VISIBLE;
        intro.setVisibility(connected ? View.GONE : View.VISIBLE);
        controls.setVisibility(connected ? View.VISIBLE : View.GONE);
        boolean saved = !RemoteService.savedPairing(this).isEmpty();
        updateText(connectionButton, connected ? "Управление подключением"
            : serviceRunning ? "Подключение…" : saved ? "Подключиться" : "Найти компьютер");
        if (!Boolean.valueOf(!connected).equals(connectionButton.getTag())) {
            connectionButton.setTag(!connected);
            styleButton(connectionButton, !connected);
        }
        if (!connected) return;
        renderMedia(state.optJSONObject("media"));
        JSONObject audio = state.optJSONObject("audio");
        volumeUnavailable.setVisibility(audio == null ? View.VISIBLE : View.GONE);
        volumeControls.setVisibility(audio == null ? View.GONE : View.VISIBLE);
        volumeValue.setVisibility(audio == null ? View.GONE : View.VISIBLE);
        if (audio != null) {
            volume.sync(audio.optInt("value"));
            mute.setText(audio.optBoolean("muted") ? "Включить звук" : "Выключить звук");
        }
        renderDisplays(state.optJSONArray("displays"));
        if (reveal) enter(controls);
    }

    private void renderMedia(JSONObject media) {
        boolean available = media != null;
        String title = available ? RemoteService.title(media) : "Ничего не играет";
        if (!TextUtils.equals(trackName.getText(), title)) {
            trackName.setText(title);
            enter(trackName);
        }
        String byline = available ? media.optString("artist") : "";
        updateText(artist, byline);
        artist.setVisibility(byline.isEmpty() ? View.GONE : View.VISIBLE);
        mediaControls.setVisibility(available ? View.VISIBLE : View.GONE);
        trackDuration = available ? media.optLong("duration") : 0;
        timeline.setVisibility(trackDuration > 0 ? View.VISIBLE : View.GONE);
        if (!available) return;
        boolean playing = media.optBoolean("playing");
        if (!Boolean.valueOf(playing).equals(play.getTag())) {
            play.setTag(playing);
            play.setImageResource(playing ? R.drawable.ic_pause : R.drawable.ic_play);
            play.setContentDescription(playing ? "Пауза" : "Играть");
        }
        enable(previous, media.optBoolean("previous"));
        enable(play, media.optBoolean("toggle"));
        enable(next, media.optBoolean("next"));
        if (trackDuration > 0) {
            long current = media.optLong("position");
            position.sync((int)Math.round(1000.0 * current / trackDuration));
            position.view.setEnabled(media.optBoolean("seek"));
            duration.setText(formatTime(trackDuration));
        }
    }

    private void renderDisplays(JSONArray entries) {
        int count = entries == null ? 0 : entries.length();
        brightnessUnavailable.setVisibility(count == 0 ? View.VISIBLE : View.GONE);
        boolean same = count == displays.size();
        for (int i = 0; same && i < count; i++) same = displays.get(i).id.equals(entries.optJSONObject(i).optString("id"));
        if (!same) {
            brightnessRows.removeAllViews();
            displays.clear();
            for (int i = 0; i < count; i++) displays.add(new DisplayRow(entries.optJSONObject(i).optString("id")));
        }
        for (int i = 0; i < count; i++) {
            JSONObject item = entries.optJSONObject(i);
            DisplayRow display = displays.get(i);
            display.name.setText(item.optString("name"));
            display.slider.view.setContentDescription("Яркость · " + item.optString("name"));
            display.slider.sync(item.optInt("value"));
        }
    }

    private void showConnectionDialog() {
        String saved = RemoteService.savedPairing(this);
        if (saved.isEmpty()) {
            showPairingDialog();
            return;
        }
        new AlertDialog.Builder(this).setTitle("Подключение")
            .setItems(new String[] { running ? "Отключиться" : "Подключиться снова", "Найти компьютер" }, (dialog, index) -> {
                if (index == 1) showPairingDialog();
                else if (running) stopService(new Intent(this, RemoteService.class));
                else connect(saved);
            }).show();
    }

    private void showPairingDialog() {
        if (pairingDialog != null) return;
        Dialog dialog = new Dialog(this);
        pairingDialog = dialog;
        dialog.requestWindowFeature(Window.FEATURE_NO_TITLE);
        ScrollView scroll = new ScrollView(this);
        LinearLayout panel = vertical();
        panel.setPadding(dp(16), dp(14), dp(16), dp(14));
        scroll.setBackground(shape(surface, 12, true));
        scroll.addView(panel);
        dialog.setContentView(scroll);
        dialog.setOnDismissListener(ignored -> {
            pairingDialog = null;
            cancelPairing();
        });
        showComputers(dialog, panel, "");
        dialog.show();
        Window window = dialog.getWindow();
        if (window != null) {
            window.setBackgroundDrawable(new ColorDrawable(Color.TRANSPARENT));
            window.setLayout(Math.min(dp(392), getResources().getDisplayMetrics().widthPixels - dp(32)), WRAP);
        }
        enter(panel);
    }

    private void showComputers(Dialog dialog, LinearLayout panel, String message) {
        panel.removeAllViews();
        TextView heading = label("Подключение к ПК", 21, ink, MEDIUM);
        markHeading(heading);
        panel.addView(heading);
        TextView feedback = label(message.isEmpty() ? "Ищем TrayMixer в локальной сети…" : message, 14, muted, SANS);
        feedback.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        add(panel, feedback, 9);
        LinearLayout computers = vertical();
        panel.addView(computers);

        EditText address = new EditText(this);
        address.setHint("Например, 192.168.1.66");
        address.setContentDescription("IP-адрес компьютера");
        address.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        address.setSingleLine(true);
        address.setTextSize(15);
        address.setTextColor(ink);
        address.setHintTextColor(muted);
        address.setBackgroundTintList(ColorStateList.valueOf(accent));
        address.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
        address.setVisibility(View.GONE);
        add(panel, address, 8);
        Button manual = button("Указать IP-адрес", false);
        manual.setOnClickListener(v -> {
            if (address.getVisibility() == View.GONE) {
                address.setVisibility(View.VISIBLE);
                enter(address);
                manual.setText("Отправить запрос");
                return;
            }
            String ip = address.getText().toString().trim();
            if (RemoteConnection.validAddress(ip)) requestPairing(dialog, panel, new RemoteConnection.Computer(ip, ip));
            else address.setError("Введите IPv4-адрес из окна TrayMixer на ПК");
        });
        add(panel, manual, 10);
        Button refresh = button("Повторить поиск", false);
        enable(refresh, false);
        refresh.setOnClickListener(v -> showComputers(dialog, panel, ""));
        add(panel, refresh, 7);
        Button cancel = button("Закрыть", false);
        cancel.setOnClickListener(v -> dialog.dismiss());
        add(panel, cancel, 7);
        new Thread(() -> {
            java.util.List<RemoteConnection.Computer> entries;
            try { entries = RemoteConnection.discover(); }
            catch (Exception e) { entries = java.util.Collections.emptyList(); }
            var found = entries;
            runOnUiThread(() -> {
                if (pairingDialog != dialog || feedback.getParent() != panel) return;
                if (!found.isEmpty()) {
                    if (message.isEmpty()) feedback.setText("Выберите компьютер");
                    for (var pc : found) {
                        Button item = button(pc.name().isEmpty() ? pc.address() : pc.name() + "  ·  " + pc.address(), false);
                        item.setGravity(Gravity.START | Gravity.CENTER_VERTICAL);
                        item.setOnClickListener(v -> requestPairing(dialog, panel, pc));
                        add(computers, item, 8);
                    }
                    enter(computers);
                } else if (message.isEmpty()) feedback.setText("Компьютер не найден. Проверьте сеть или укажите IP-адрес из окна TrayMixer на ПК.");
                enable(refresh, true);
            });
        }, "TrayMixer discovery").start();
    }

    private void requestPairing(Dialog dialog, LinearLayout panel, RemoteConnection.Computer pc) {
        var keyboard = getSystemService(android.view.inputmethod.InputMethodManager.class);
        keyboard.hideSoftInputFromWindow(panel.getWindowToken(), 0);
        panel.removeAllViews();
        TextView title = label(pc.name(), 21, ink, MEDIUM);
        title.setMaxLines(2);
        title.setEllipsize(TextUtils.TruncateAt.END);
        markHeading(title);
        panel.addView(title);
        TextView feedback = label("Отправляем запрос…", 14, muted, SANS);
        feedback.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        add(panel, feedback, 10);
        TextView digits = label("", 32, accent, MONO);
        digits.setGravity(Gravity.CENTER);
        digits.setPadding(dp(8), dp(12), dp(8), dp(12));
        digits.setBackground(shape(tint, 8, true));
        digits.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        digits.setVisibility(View.GONE);
        add(panel, digits, 12);
        Button cancel = button("Отменить запрос", false);
        cancel.setOnClickListener(v -> {
            cancelPairing();
            showComputers(dialog, panel, "");
        });
        Button match = button("Коды совпадают", true);
        match.setVisibility(View.GONE);
        match.setOnClickListener(v -> {
            codeConfirmed = true;
            match.setVisibility(View.GONE);
            feedback.setText("Ожидаем подтверждения на ПК…");
            finishPairing(dialog);
        });
        add(panel, match, 14);
        add(panel, cancel, 8);
        enter(panel);
        var attempt = new RemoteConnection.PairingAttempt(pc.address());
        pairingAttempt = attempt;
        new Thread(() -> {
            try (attempt) {
                String saved = attempt.request(code -> runOnUiThread(() -> {
                    if (pairingAttempt != attempt) return;
                    digits.setText(code.substring(0, 3) + " " + code.substring(3));
                    digits.setVisibility(View.VISIBLE);
                    enter(digits);
                    match.setVisibility(View.VISIBLE);
                    feedback.setText("Сравните этот код с кодом на ПК. Если они совпадают, подтвердите на обоих устройствах.");
                }));
                runOnUiThread(() -> {
                    if (pairingAttempt != attempt) return;
                    approvedPairing = saved;
                    finishPairing(dialog);
                });
            } catch (Exception e) {
                runOnUiThread(() -> {
                    if (pairingAttempt != attempt) return;
                    cancelPairing();
                    String message = e instanceof RemoteConnection.PairingStatus ? e.getMessage()
                        : "Связь с ПК прервалась. Проверьте, что пульт включён и оба устройства в одной сети.";
                    showComputers(dialog, panel, message);
                });
            }
        }, "TrayMixer pairing").start();
    }

    private void finishPairing(Dialog dialog) {
        if (!codeConfirmed || approvedPairing == null) return;
        String saved = approvedPairing;
        dialog.dismiss();
        connect(saved);
    }

    private void cancelPairing() {
        var attempt = pairingAttempt;
        pairingAttempt = null;
        approvedPairing = null;
        codeConfirmed = false;
        if (attempt != null) new Thread(attempt::cancel, "TrayMixer cancel pairing").start();
    }

    private void connect(String code) {
        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
            && !getPreferences(MODE_PRIVATE).getBoolean("askedForNotifications", false)) {
            pendingCode = code;
            getPreferences(MODE_PRIVATE).edit().putBoolean("askedForNotifications", true).apply();
            requestPermissions(new String[] { Manifest.permission.POST_NOTIFICATIONS }, 1);
        } else RemoteService.connect(this, code);
    }

    @Override public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] result) {
        super.onRequestPermissionsResult(requestCode, permissions, result);
        if (requestCode == 1 && pendingCode != null) {
            RemoteService.connect(this, pendingCode);
            pendingCode = null;
        }
    }

    @Override protected void onSaveInstanceState(Bundle state) {
        super.onSaveInstanceState(state);
        state.putString("pendingCode", pendingCode);
    }

    private final class DisplayRow {
        final String id;
        final TextView name;
        final Slider slider;

        DisplayRow(String id) {
            this.id = id;
            LinearLayout header = row();
            name = label("", 14, muted, SANS);
            TextView value = label("", 14, ink, MONO);
            header.addView(name, new LinearLayout.LayoutParams(0, WRAP, 1));
            header.addView(value);
            add(brightnessRows, header, 10);
            slider = new Slider("Яркость", 100, true, level -> RemoteService.level("brightness", id, level));
            slider.preview = level -> value.setText(getString(R.string.percent_value, level));
            brightnessRows.addView(slider.view, new LinearLayout.LayoutParams(MATCH, dp(48)));
        }
    }

    private interface SetLevel { void set(int value); }

    private final class Slider implements SeekBar.OnSeekBarChangeListener {
        final SeekBar view;
        final SetLevel commit;
        final boolean live;
        SetLevel preview;
        boolean touching;
        long pendingUntil;
        long lastSent;
        int sent = -1;

        Slider(String label, int max, boolean live, SetLevel commit) {
            this.live = live;
            this.commit = commit;
            view = new SeekBar(MainActivity.this);
            view.setMax(max);
            view.setContentDescription(label);
            view.setPadding(dp(8), 0, dp(8), 0);
            view.setProgressTintList(ColorStateList.valueOf(accent));
            GradientDrawable ring = shape(isDark() ? tint : Color.WHITE, 11, false);
            ring.setSize(dp(22), dp(22));
            ring.setStroke(dp(1), isDark() ? color("#606060") : color("#b6b6b6"));
            view.setThumb(new LayerDrawable(new android.graphics.drawable.Drawable[] {
                ring, new InsetDrawable(shape(accent, 8, false), dp(5))
            }));
            view.setProgressBackgroundTintList(ColorStateList.valueOf(line));
            view.setKeyProgressIncrement(max / 20);
            view.setOnSeekBarChangeListener(this);
        }

        void sync(int value) {
            if (touching || (value != view.getProgress() && SystemClock.elapsedRealtime() < pendingUntil)) return;
            pendingUntil = 0;
            if (value != view.getProgress()) view.setProgress(value, ValueAnimator.areAnimatorsEnabled());
            if (preview != null) preview.set(view.getProgress());
        }

        private void send() {
            lastSent = SystemClock.elapsedRealtime();
            pendingUntil = lastSent + 2000;
            sent = view.getProgress();
            commit.set(sent);
        }

        @Override public void onStartTrackingTouch(SeekBar bar) { touching = true; sent = -1; }
        @Override public void onStopTrackingTouch(SeekBar bar) {
            touching = false;
            if (sent != bar.getProgress()) send();
        }
        @Override public void onProgressChanged(SeekBar bar, int value, boolean fromUser) {
            if (!fromUser) return;
            if (preview != null) preview.set(value);
            if (!touching || (live && SystemClock.elapsedRealtime() - lastSent >= 130)) send();
        }
    }

    private LinearLayout row() {
        LinearLayout layout = new LinearLayout(this);
        layout.setGravity(Gravity.CENTER_VERTICAL);
        return layout;
    }

    private LinearLayout vertical() {
        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        return layout;
    }

    private LinearLayout card() {
        LinearLayout layout = vertical();
        layout.setPadding(dp(16), dp(14), dp(16), dp(14));
        layout.setBackground(shape(surface, 8, true));
        return layout;
    }

    private TextView label(String text, int size, int foreground, Typeface font) {
        TextView label = new TextView(this);
        label.setText(text);
        label.setTextSize(size);
        label.setTextColor(foreground);
        label.setTypeface(font);
        label.setIncludeFontPadding(false);
        label.setLineSpacing(dp(2), 1f);
        return label;
    }

    private Button button(String text, boolean filled) {
        Button button = new Button(this);
        button.setText(text);
        button.setAllCaps(false);
        button.setTextSize(14);
        button.setTypeface(MEDIUM);
        button.setMinHeight(dp(48));
        button.setMinimumHeight(dp(48));
        button.setPadding(dp(12), dp(8), dp(12), dp(8));
        press(button);
        styleButton(button, filled);
        return button;
    }

    private void styleButton(Button button, boolean filled) {
        button.setTextColor(filled ? onPrimary : ink);
        button.setBackground(ripple(filled ? primary : surface, 8, !filled));
    }

    private ImageButton icon(int drawable, String description, boolean filled) {
        ImageButton button = new ImageButton(this);
        button.setImageResource(drawable);
        button.setImageTintList(ColorStateList.valueOf(filled ? onPrimary : accent));
        button.setContentDescription(description);
        button.setBackground(ripple(filled ? primary : tint, 9, false));
        press(button);
        return button;
    }

    private void press(View view) {
        if (!ValueAnimator.areAnimatorsEnabled()) {
            view.setStateListAnimator(null);
            return;
        }
        StateListAnimator states = new StateListAnimator();
        states.addState(new int[] { android.R.attr.state_pressed, android.R.attr.state_enabled }, scale(view, .96f));
        states.addState(new int[0], scale(view, 1));
        view.setStateListAnimator(states);
    }

    private ObjectAnimator scale(View view, float end) {
        ObjectAnimator animator = ObjectAnimator.ofPropertyValuesHolder(view,
            PropertyValuesHolder.ofFloat(View.SCALE_X, end), PropertyValuesHolder.ofFloat(View.SCALE_Y, end));
        animator.setDuration(125);
        animator.setInterpolator(EASE_OUT);
        return animator;
    }

    private void enter(View view) {
        if (!ValueAnimator.areAnimatorsEnabled()) return;
        view.animate().cancel();
        view.setAlpha(0f);
        view.setTranslationY(dp(5));
        view.animate().alpha(1f).translationY(0f).setDuration(180).setInterpolator(EASE_OUT).start();
    }

    private void updateText(TextView view, String text) {
        if (!TextUtils.equals(view.getText(), text)) view.setText(text);
    }

    private void enable(View view, boolean enabled) {
        view.setEnabled(enabled);
        view.setAlpha(enabled ? 1f : .45f);
    }

    private void markHeading(View view) {
        if (Build.VERSION.SDK_INT >= 28) view.setAccessibilityHeading(true);
    }

    private GradientDrawable shape(int fill, int radius, boolean stroke) {
        GradientDrawable shape = new GradientDrawable();
        shape.setColor(fill);
        shape.setCornerRadius(dp(radius));
        if (stroke) shape.setStroke(dp(1), line);
        return shape;
    }

    private RippleDrawable ripple(int fill, int radius, boolean stroke) {
        return new RippleDrawable(ColorStateList.valueOf((fill == primary ? onPrimary : ink) & 0x00ffffff | 0x1f000000),
            shape(fill, radius, stroke), shape(Color.WHITE, radius, false));
    }

    private void add(LinearLayout parent, View child, int margin) {
        LinearLayout.LayoutParams layout = new LinearLayout.LayoutParams(MATCH, WRAP);
        layout.topMargin = dp(margin);
        parent.addView(child, layout);
    }

    private int dp(int value) { return Math.round(value * getResources().getDisplayMetrics().density); }
    private static int color(String hex) { return Color.parseColor(hex); }

    private static String formatTime(long millis) {
        long seconds = millis / 1000;
        if (seconds >= 3600) return String.format(Locale.ROOT, "%d:%02d:%02d", seconds / 3600, seconds / 60 % 60, seconds % 60);
        return String.format(Locale.ROOT, "%d:%02d", seconds / 60, seconds % 60);
    }
}
