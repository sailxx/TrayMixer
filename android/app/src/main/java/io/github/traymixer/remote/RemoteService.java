package io.github.traymixer.remote;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.media.MediaMetadata;
import android.media.VolumeProvider;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.widget.Toast;

import org.json.JSONObject;

import java.util.Objects;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;

import javax.net.ssl.SSLHandshakeException;

public final class RemoteService extends Service {
    private static final String CHANNEL = "pc_remote";
    private static final int NOTICE = 1;
    private static final String PAIRING = "pairing";
    private static final String STOP = "disconnect";

    interface Observer { void changed(JSONObject state, String status, boolean running); }

    private static RemoteService instance;
    private static Observer observer;

    static String savedPairing(Context context) {
        String saved = context.getSharedPreferences(PAIRING, MODE_PRIVATE).getString(PAIRING, "");
        return saved.startsWith("TM2:") ? saved : "";
    }

    static void connect(Context context, String code) {
        context.getSharedPreferences(PAIRING, MODE_PRIVATE).edit().putString(PAIRING, code).apply();
        context.startForegroundService(new Intent(context, RemoteService.class));
    }

    static void observe(Observer next) {
        observer = next;
        if (next != null) {
            RemoteService current = instance;
            next.changed(current == null ? null : current.state,
                current == null ? "" : current.status, current != null);
        }
    }

    static void command(String action, String id, long value) {
        RemoteService service = instance;
        if (service != null && service.state != null) service.enqueue(action, id, value);
    }

    static void level(String action, String id, int value) {
        RemoteService service = instance;
        if (service == null || service.state == null) return;
        service.levels.put(id == null ? "" : id, new Level(service.connection, action, id, value));
        service.scheduleLevels();
    }

    private record Level(RemoteConnection source, String action, String id, int value) {}

    private final Handler main = new Handler(Looper.getMainLooper());
    private final ScheduledThreadPoolExecutor worker = new ScheduledThreadPoolExecutor(1);
    private final ConcurrentHashMap<String, Level> levels = new ConcurrentHashMap<>();
    private final AtomicBoolean levelWork = new AtomicBoolean();
    private NotificationManager notifications;
    private MediaSession session;
    private PendingIntent open;
    private volatile RemoteConnection connection;
    private String code;
    private JSONObject state;
    private String status = "Подключаемся…";
    private String lastNotice;
    private String lastMetadata;
    private VolumeProvider volumeProvider;

    @Override public void onCreate() {
        super.onCreate();
        notifications = getSystemService(NotificationManager.class);
        NotificationChannel channel = new NotificationChannel(CHANNEL, "Пульт ПК", NotificationManager.IMPORTANCE_LOW);
        channel.setShowBadge(false);
        notifications.createNotificationChannel(channel);
        open = PendingIntent.getActivity(this, 0,
            new Intent(this, MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE);
        session = new MediaSession(this, "TrayMixer");
        session.setSessionActivity(open);
        session.setCallback(new MediaSession.Callback() {
            @Override public void onPlay() { command("play", null, 0); }
            @Override public void onPause() { command("pause", null, 0); }
            @Override public void onSkipToPrevious() { command("previous", null, 0); }
            @Override public void onSkipToNext() { command("next", null, 0); }
            @Override public void onSeekTo(long position) { command("seek", null, position); }
        });
        instance = this;
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && STOP.equals(intent.getAction())) {
            stopSelf();
            return START_NOT_STICKY;
        }
        String saved = savedPairing(this);
        if (connection == null || !saved.equals(code)) {
            if (connection != null) worker.execute(connection::close);
            try {
                connection = new RemoteConnection(RemoteConnection.Pairing.parse(saved));
                code = saved;
            } catch (IllegalArgumentException e) {
                startForeground(NOTICE, buildNotice(null));
                stopSelf();
                return START_NOT_STICKY;
            }
            state = null;
            session.setActive(false);
            status = "Подключаемся…";
            lastNotice = null;
            startForeground(NOTICE, buildNotice(null));
            publish();
            if (worker.getTaskCount() == 0)
                worker.scheduleWithFixedDelay(() -> request(connection, "state", null, 0), 0, 1300, TimeUnit.MILLISECONDS);
        }
        if (intent != null && intent.getAction() != null) command(intent.getAction(), null, 0);
        return START_STICKY;
    }

    private void enqueue(String action, String id, long value) {
        RemoteConnection current = connection;
        worker.execute(() -> request(current, action, id, value));
    }

    private void scheduleLevels() {
        if (!levelWork.compareAndSet(false, true)) return;
        worker.execute(() -> {
            try {
                levels.forEach((key, level) -> {
                    if (levels.remove(key, level) && level.source == connection)
                        request(level.source, level.action, level.id, level.value, true);
                });
            } finally {
                main.post(() -> {
                    levelWork.set(false);
                    if (instance == this && !levels.isEmpty()) scheduleLevels();
                });
            }
        });
    }

    private void request(RemoteConnection current, String action, String id, long value) {
        request(current, action, id, value, false);
    }

    private void request(RemoteConnection current, String action, String id, long value, boolean fast) {
        if (current == null) return;
        try {
            JSONObject message = new JSONObject().put("action", action);
            if (id != null) message.put("id", id);
            message.put(action.equals("seek") ? "position" : "value", value);
            if (fast) message.put("fast", true);
            JSONObject result = current.exchange(message);
            if (!fast || result.has("pc")) main.post(() -> update(current, result, ""));
            else if (!result.isNull("error")) main.post(() -> {
                if (instance == this && current == connection)
                    Toast.makeText(this, "ПК не выполнил команду", Toast.LENGTH_SHORT).show();
            });
        } catch (RemoteConnection.PairingException | SSLHandshakeException e) {
            main.post(() -> update(current, null, "Подключите этот ПК заново"));
        } catch (Exception e) {
            main.post(() -> update(current, null, "Ожидаем ПК в сети"));
        }
    }

    private void update(RemoteConnection source, JSONObject result, String failure) {
        if (source != connection || instance != this) return;
        state = result;
        status = failure;
        JSONObject media = result == null ? null : result.optJSONObject("media");
        JSONObject audio = result == null ? null : result.optJSONObject("audio");
        syncSession(media, audio);
        String noticeKey = media == null ? "connection\n" + (result == null ? failure : result.optString("pc")) :
            "media\n" + media.optString("title") + "\n" + media.optString("artist") + "\n"
                + media.optBoolean("playing") + media.optBoolean("previous") + media.optBoolean("toggle") + media.optBoolean("next");
        if (!Objects.equals(noticeKey, lastNotice)) {
            lastNotice = noticeKey;
            notifications.notify(NOTICE, buildNotice(media));
        }
        if (result != null && !result.isNull("error"))
            Toast.makeText(this, "ПК не выполнил команду", Toast.LENGTH_SHORT).show();
        publish();
    }

    private void publish() {
        if (observer != null) observer.changed(state, status, true);
    }

    private void syncSession(JSONObject media, JSONObject audio) {
        if (media == null) {
            if (session.isActive()) {
                session.setActive(false);
                session.setMetadata(null);
            }
            lastMetadata = null;
            return;
        }
        long actions = media.optBoolean("toggle") ?
            PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE | PlaybackState.ACTION_PLAY_PAUSE : 0;
        if (media.optBoolean("previous")) actions |= PlaybackState.ACTION_SKIP_TO_PREVIOUS;
        if (media.optBoolean("next")) actions |= PlaybackState.ACTION_SKIP_TO_NEXT;
        if (media.optBoolean("seek")) actions |= PlaybackState.ACTION_SEEK_TO;
        boolean playing = media.optBoolean("playing");
        session.setPlaybackState(new PlaybackState.Builder().setActions(actions)
            .setState(playing ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED,
                media.optLong("duration") > 0 ? media.optLong("position") : PlaybackState.PLAYBACK_POSITION_UNKNOWN,
                playing ? 1f : 0f).build());
        long length = media.optLong("duration");
        String metadataKey = title(media) + "\n" + media.optString("artist") + "\n" + length;
        if (!metadataKey.equals(lastMetadata)) {
            lastMetadata = metadataKey;
            MediaMetadata.Builder metadata = new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, title(media))
                .putString(MediaMetadata.METADATA_KEY_ARTIST, media.optString("artist"));
            if (length > 0) metadata.putLong(MediaMetadata.METADATA_KEY_DURATION, length);
            session.setMetadata(metadata.build());
        }
        if (audio != null) {
            int level = audio.optInt("value");
            if (volumeProvider == null) {
                volumeProvider = new VolumeProvider(VolumeProvider.VOLUME_CONTROL_ABSOLUTE, 100, level) {
                    @Override public void onSetVolumeTo(int value) { main.post(() -> command("volume", null, value)); }
                    @Override public void onAdjustVolume(int direction) {
                        main.post(() -> command("volume", null, Math.max(0, Math.min(100, getCurrentVolume() + direction * 4))));
                    }
                };
                session.setPlaybackToRemote(volumeProvider);
            } else if (volumeProvider.getCurrentVolume() != level) volumeProvider.setCurrentVolume(level);
        }
        session.setActive(true);
    }

    static String title(JSONObject media) {
        String title = media.optString("title");
        return title.isEmpty() ? "Медиа на ПК" : title;
    }

    private Notification buildNotice(JSONObject media) {
        Notification.Builder builder = new Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.ic_remote).setContentIntent(open)
            .setOnlyAlertOnce(true).setShowWhen(false).setOngoing(true);
        if (media == null) {
            return builder.setContentTitle("TrayMixer")
                .setContentText(state == null ? status : state.optString("pc") + " · На связи")
                .addAction(action(STOP, R.drawable.ic_remote, "Отключить")).build();
        }
        boolean playing = media.optBoolean("playing");
        builder.setContentTitle(title(media)).setContentText(media.optString("artist"))
            .setCategory(Notification.CATEGORY_TRANSPORT);
        int count = 0;
        if (media.optBoolean("previous")) { builder.addAction(action("previous", R.drawable.ic_previous, "Предыдущий")); count++; }
        if (media.optBoolean("toggle")) {
            builder.addAction(playing ? action("pause", R.drawable.ic_pause, "Пауза") : action("play", R.drawable.ic_play, "Играть"));
            count++;
        }
        if (media.optBoolean("next")) { builder.addAction(action("next", R.drawable.ic_next, "Следующий")); count++; }
        int[] compact = new int[count];
        for (int i = 0; i < count; i++) compact[i] = i;
        return builder.setStyle(new Notification.MediaStyle().setMediaSession(session.getSessionToken())
            .setShowActionsInCompactView(compact)).build();
    }

    private Notification.Action action(String command, int icon, String label) {
        PendingIntent send = PendingIntent.getService(this, 0,
            new Intent(this, RemoteService.class).setAction(command), PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Action.Builder(icon, label, send).build();
    }

    @Override public IBinder onBind(Intent intent) { return null; }

    @Override public void onDestroy() {
        instance = null;
        worker.getQueue().clear();
        if (connection != null) worker.execute(connection::close);
        worker.shutdown();
        session.release();
        stopForeground(STOP_FOREGROUND_REMOVE);
        if (observer != null) observer.changed(null, "", false);
        super.onDestroy();
    }
}
