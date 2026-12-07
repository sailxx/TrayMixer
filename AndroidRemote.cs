using System;
using System.Collections.Generic;
using System.Drawing;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Net;
using System.Net.NetworkInformation;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Threading;
using System.Threading.Tasks;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using Microsoft.Win32;

namespace TrayMixer
{
    sealed class AndroidRemote : IDisposable
    {
        const int Port = 52715;
        const string DiscoveryRequest = "TrayMixer/2 discover";
        const string Config = @"Software\TrayMixer";
        const string IdentityValue = "AndroidRemoteIdentityV2";
        const string LegacyIdentityValue = "AndroidRemoteIdentity";
        readonly Control dispatcher;
        readonly Func<string, int, object> volume;
        readonly float scale;
        readonly Func<int> backdrop;
        readonly object gate = new object();
        readonly HashSet<TcpClient> clients = new HashSet<TcpClient>();
        TcpListener listener;
        UdpClient discovery;
        X509Certificate2 certificate;
        bool pairingPending;
        long lastPairing;
        long lastScan;
        string startupError;

        public AndroidRemote(Control dispatcher, Func<string, int, object> volume, float scale, Func<int> backdrop)
        {
            this.dispatcher = dispatcher;
            this.volume = volume;
            this.scale = scale;
            this.backdrop = backdrop;
            try
            {
                bool migrate = false;
                using (var key = Registry.CurrentUser.OpenSubKey(Config))
                {
                    var saved = key == null ? null : key.GetValue(IdentityValue) as byte[];
                    if (saved != null) Start(saved);
                    else migrate = key != null && key.GetValue(LegacyIdentityValue) is byte[];
                }
                // The old pairing code exposed its token, so it cannot serve as the credential signing key.
                if (migrate) Enable();
            }
            catch (Exception e) { startupError = e.Message; }
        }

        static byte[] NewIdentity()
        {
            var token = RandomBytes(32);
            using (var rsa = new RSACng(2048))
            {
                var request = new CertificateRequest("CN=TrayMixer", rsa, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
                request.CertificateExtensions.Add(new X509KeyUsageExtension(
                    X509KeyUsageFlags.DigitalSignature | X509KeyUsageFlags.KeyEncipherment, true));
                using (var cert = request.CreateSelfSigned(DateTimeOffset.UtcNow.AddMinutes(-5), DateTimeOffset.UtcNow.AddYears(10)))
                    return ProtectedData.Protect(token.Concat(cert.Export(X509ContentType.Pfx)).ToArray(), null, DataProtectionScope.CurrentUser);
            }
        }

        void Enable()
        {
            using (var key = Registry.CurrentUser.CreateSubKey(Config))
            {
                var identity = key.GetValue(IdentityValue) as byte[] ?? NewIdentity();
                Start(identity);
                try
                {
                    key.SetValue(IdentityValue, identity, RegistryValueKind.Binary);
                    key.DeleteValue(LegacyIdentityValue, false);
                }
                catch { Dispose(); throw; }
            }
        }

        void Start(byte[] saved)
        {
            var identity = ProtectedData.Unprotect(saved, null, DataProtectionScope.CurrentUser);
            var token = identity.Take(32).ToArray();
            var cert = new X509Certificate2(identity.Skip(32).ToArray(), "",
                X509KeyStorageFlags.UserKeySet);
            var server = new TcpListener(IPAddress.Any, Port);
            UdpClient probe = null;
            try
            {
                server.ExclusiveAddressUse = true;
                server.Start(8);
                probe = new UdpClient(AddressFamily.InterNetwork) { ExclusiveAddressUse = true };
                probe.Client.Bind(new IPEndPoint(IPAddress.Any, Port));
            }
            catch { if (probe != null) probe.Close(); server.Stop(); cert.Dispose(); throw; }
            lock (gate)
            {
                listener = server;
                discovery = probe;
                certificate = cert;
                Task.Run(() => Accept(server, cert, token));
                Task.Run(() => Discover(probe));
            }
        }

        static async Task Discover(UdpClient probe)
        {
            var answer = Encoding.UTF8.GetBytes("TrayMixer/2 " + Environment.MachineName);
            while (true)
            {
                try
                {
                    var packet = await probe.ReceiveAsync().ConfigureAwait(false);
                    if (IsLocal(packet.RemoteEndPoint.Address) &&
                        Encoding.UTF8.GetString(packet.Buffer) == DiscoveryRequest)
                        await probe.SendAsync(answer, answer.Length, packet.RemoteEndPoint).ConfigureAwait(false);
                }
                catch (ObjectDisposedException) { return; }
                catch (SocketException e) { if (e.SocketErrorCode != SocketError.ConnectionReset) return; }
            }
        }

        async Task Accept(TcpListener server, X509Certificate2 cert, byte[] token)
        {
            while (true)
            {
                TcpClient client;
                try { client = await server.AcceptTcpClientAsync().ConfigureAwait(false); }
                catch (SocketException) { return; }
                catch (ObjectDisposedException) { return; }
                lock (gate)
                {
                    if (listener != server || clients.Count >= 8 ||
                        !IsLocal(((IPEndPoint)client.Client.RemoteEndPoint).Address))
                    {
                        client.Close();
                        continue;
                    }
                    clients.Add(client);
                    ThreadPool.QueueUserWorkItem(delegate { Serve(client, cert, token); });
                }
            }
        }

        static bool IsLocal(IPAddress address)
        {
            var bytes = address.GetAddressBytes();
            return bytes.Length == 4 && (bytes[0] == 127 || bytes[0] == 10 ||
                (bytes[0] == 172 && bytes[1] >= 16 && bytes[1] <= 31) ||
                (bytes[0] == 192 && bytes[1] == 168) || (bytes[0] == 169 && bytes[1] == 254));
        }

        void Serve(TcpClient client, X509Certificate2 cert, byte[] token)
        {
            try
            {
                client.ReceiveTimeout = 15000;
                client.SendTimeout = 5000;
                client.NoDelay = true;
                using (var secure = new SslStream(client.GetStream()))
                {
                    secure.AuthenticateAsServer(cert, false, SslProtocols.Tls12, false);
                    var utf8 = new UTF8Encoding(false, true);
                    using (var reader = new StreamReader(secure, utf8, false, 1024, true))
                    using (var writer = new StreamWriter(secure, utf8, 1024, true) { AutoFlush = true, NewLine = "\n" })
                    {
                        string login = ReadLine(reader) ?? "";
                        if (login == "pair")
                        {
                            Pair(client, cert, token, reader, writer);
                            return;
                        }
                        var supplied = Convert.FromBase64String(login);
                        bool valid = supplied.Length == 48 && Matches(Credential(token, supplied.Take(16).ToArray()), supplied);
                        if (!valid) { writer.WriteLine("{\"error\":\"pairing\"}"); return; }
                        writer.WriteLine("{\"ok\":true}");
                        var json = new JavaScriptSerializer { MaxJsonLength = 65536, RecursionLimit = 12 };
                        var media = new WindowsMedia();
                        string line;
                        while ((line = ReadLine(reader)) != null)
                        {
                            var command = json.DeserializeObject(line) as Dictionary<string, object>;
                            if (command == null) return;
                            writer.WriteLine(json.Serialize(Handle(media, command)));
                        }
                    }
                }
            }
            catch (Exception e) { System.Diagnostics.Debug.WriteLine(e); }
            finally
            {
                client.Close();
                lock (gate) clients.Remove(client);
            }
        }

        static byte[] RandomBytes(int count)
        {
            var result = new byte[count];
            using (var random = RandomNumberGenerator.Create()) random.GetBytes(result);
            return result;
        }

        static byte[] Credential(byte[] token, byte[] id)
        {
            using (var mac = new HMACSHA256(token)) return id.Concat(mac.ComputeHash(id)).ToArray();
        }

        void Pair(TcpClient client, X509Certificate2 cert, byte[] token, StreamReader reader, StreamWriter writer)
        {
            var json = new JavaScriptSerializer { MaxJsonLength = 4096, RecursionLimit = 8 };
            byte[] serverNonce = RandomBytes(32);
            byte[] pin, commitment;
            // Commit before seeing the phone nonce so each side gets one guess at the displayed code.
            using (var hash = SHA256.Create())
            {
                pin = hash.ComputeHash(cert.RawData);
                commitment = hash.ComputeHash(serverNonce);
            }
            writer.WriteLine(json.Serialize(new { commitment = Convert.ToBase64String(commitment) }));
            var request = json.DeserializeObject(ReadLine(reader) ?? "") as Dictionary<string, object>;
            if (request == null) return;
            var phoneNonce = Convert.FromBase64String(Get(request, "nonce", ""));
            if (phoneNonce.Length != 32) return;
            bool busy;
            lock (gate)
            {
                long now = DateTime.UtcNow.Ticks;
                if (listener == null || certificate != cert) return;
                busy = pairingPending || now - lastPairing < TimeSpan.TicksPerSecond * 3;
                if (!busy)
                {
                    pairingPending = true;
                    lastPairing = now;
                }
            }
            if (busy)
            {
                writer.WriteLine("{\"error\":\"busy\"}");
                return;
            }
            try
            {
                var accepted = new TaskCompletionSource<bool>();
                string code;
                using (var hash = SHA256.Create())
                {
                    byte[] digest = hash.ComputeHash(pin.Concat(serverNonce).Concat(phoneNonce).ToArray());
                    uint number = (uint)digest[0] << 24 | (uint)digest[1] << 16 | (uint)digest[2] << 8 | digest[3];
                    code = (number % 1000000).ToString("D6", CultureInfo.InvariantCulture);
                }
                var address = ((IPEndPoint)client.Client.RemoteEndPoint).Address.ToString();
                writer.WriteLine(json.Serialize(new { nonce = Convert.ToBase64String(serverNonce), pc = Environment.MachineName }));
                dispatcher.BeginInvoke((Action)(() => ShowApproval(client, code, address, accepted)));
                if (!accepted.Task.Wait(TimeSpan.FromSeconds(62)) || !accepted.Task.Result)
                {
                    writer.WriteLine("{\"error\":\"denied\"}");
                    return;
                }
                writer.WriteLine(json.Serialize(new { token = Convert.ToBase64String(Credential(token, RandomBytes(16))) }));
            }
            finally { lock (gate) pairingPending = false; }
        }

        void ShowApproval(TcpClient client, string code, string address, TaskCompletionSource<bool> accepted)
        {
            using (var dialog = new RemoteDialog(scale, backdrop(), Loc.Text("Запрос на подключение", "Connection request"), 236))
            using (var deadline = new System.Windows.Forms.Timer { Interval = 500 })
            {
                dialog.TopMost = true;
                dialog.Heading(Loc.Text("Подключить Android?", "Connect Android?"), 17);
                dialog.Note(Loc.Text("Сверьте код на телефоне. Если он совпадает, подтвердите подключение.",
                    "Compare the code on your phone. Approve if it matches."), 50, 42);
                dialog.Code(code.Insert(3, " "), 105);
                dialog.Note(address, 155, 20);
                var reject = dialog.Action(Loc.Text("Отклонить", "Decline"), 18, 185, 164, false);
                reject.DialogResult = DialogResult.Cancel;
                var approve = dialog.Action(Loc.Text("Принять", "Approve"), 194, 185, 164, true);
                approve.DialogResult = DialogResult.OK;
                dialog.CancelButton = reject;
                long until = DateTime.UtcNow.AddSeconds(58).Ticks;
                deadline.Tick += delegate
                {
                    if (DateTime.UtcNow.Ticks >= until || !ClientAlive(client)) dialog.Close();
                };
                if (ClientAlive(client))
                {
                    deadline.Start();
                    accepted.TrySetResult(dialog.ShowDialog() == DialogResult.OK && ClientAlive(client));
                }
                else accepted.TrySetResult(false);
            }
        }

        static bool ClientAlive(TcpClient client)
        {
            try
            {
                var socket = client.Client;
                return socket != null && !(socket.Poll(0, SelectMode.SelectRead) && socket.Available == 0);
            }
            catch (SocketException) { return false; }
            catch (ObjectDisposedException) { return false; }
        }

        static bool Matches(byte[] expected, byte[] supplied)
        {
            if (supplied.Length != expected.Length) return false;
            int difference = 0;
            for (int i = 0; i < expected.Length; i++) difference |= expected[i] ^ supplied[i];
            return difference == 0;
        }

        static string ReadLine(StreamReader reader)
        {
            var line = new StringBuilder();
            while (line.Length < 4096)
            {
                int next = reader.Read();
                if (next < 0) return null;
                if (next == '\n') return line.ToString();
                line.Append((char)next);
            }
            throw new InvalidDataException("Remote request too long.");
        }

        static T Get<T>(Dictionary<string, object> command, string name, T fallback)
        {
            object value;
            return command.TryGetValue(name, out value) && value is T ? (T)value : fallback;
        }

        object Handle(WindowsMedia media, Dictionary<string, object> command)
        {
            string action = Get(command, "action", "");
            int value = Get(command, "value", -1);
            string error = null;
            if (action == "brightness")
            {
                string id = Get(command, "id", "");
                var display = Brightness.Find(id);
                if (display != null && value >= 0 && value <= 100) display.Set(value);
                else error = "brightness";
            }
            bool fast = Get(command, "fast", false);
            if (fast && action == "brightness") return new { error = error };
            object audio = null;
            try
            {
                string volumeAction = action == "volume" && (value < 0 || value > 100) ? "" : action;
                audio = dispatcher.Invoke(volume, volumeAction, value);
                if ((action == "volume" && volumeAction == "") || ((action == "volume" || action == "mute") && audio == null))
                    error = "volume";
            }
            catch { if (action == "volume" || action == "mute") error = "volume"; }
            if (fast && action == "volume") return new { error = error };

            long now = DateTime.UtcNow.Ticks;
            long previous = Interlocked.Read(ref lastScan);
            if (now - previous >= TimeSpan.TicksPerSecond * 5 && Interlocked.CompareExchange(ref lastScan, now, previous) == previous)
                Brightness.ScanAsync(null);
            var displays = Brightness.Displays.Select(d => new { id = d.Key, name = d.Label, value = d.Percent }).ToArray();

            MediaTrack track = null;
            try { track = WithinTimeout(media.ReadAsync(true)); }
            catch (Exception e) { System.Diagnostics.Debug.WriteLine(e); }
            if (action == "previous" || action == "next" || action == "toggle" || action == "play" || action == "pause" || action == "seek")
            {
                try
                {
                    if (track == null || !CommandMedia(track, action, command)) error = "media";
                    else track = WithinTimeout(media.ReadAsync(true));
                }
                catch { error = "media"; }
            }
            object playing = track == null || (!track.Playing && !track.Paused) ? null : new
            {
                title = Limit(track.Title),
                artist = Limit(track.Artist),
                playing = track.Playing,
                duration = track.HasTimeline ? (track.End - track.Start) / TimeSpan.TicksPerMillisecond : 0,
                position = track.HasTimeline ? (track.Position - track.Start) / TimeSpan.TicksPerMillisecond : 0,
                seek = track.CanSeek,
                toggle = track.CanExecute(MediaAction.PlayPause),
                previous = track.CanExecute(MediaAction.Previous),
                next = track.CanExecute(MediaAction.Next)
            };
            return new { pc = Environment.MachineName, audio = audio, displays = displays, media = playing, error = error };
        }

        static T WithinTimeout<T>(Task<T> task)
        {
            if (Task.WhenAny(task, Task.Delay(1800)).GetAwaiter().GetResult() != task)
                throw new TimeoutException();
            return task.GetAwaiter().GetResult();
        }

        static bool CommandMedia(MediaTrack track, string action, Dictionary<string, object> command)
        {
            if (action == "seek")
            {
                long ms = Get(command, "position", (long)Get(command, "position", -1));
                long duration = (track.End - track.Start) / TimeSpan.TicksPerMillisecond;
                return track.CanSeek && ms >= 0 && WithinTimeout(track.Seek(track.Start + Math.Min(ms, duration) * TimeSpan.TicksPerMillisecond));
            }
            if (action == "play" || action == "pause") return WithinTimeout(track.SetPlaying(action == "play"));
            var control = action == "previous" ? MediaAction.Previous : action == "next" ? MediaAction.Next : MediaAction.PlayPause;
            return track.CanExecute(control) && WithinTimeout(track.Execute(control));
        }

        static string Limit(string text)
        {
            if (text == null) return "";
            int length = Math.Min(512, text.Length);
            if (length > 0 && char.IsHighSurrogate(text[length - 1])) length--;
            return text.Substring(0, length);
        }

        public Form CreateDialog()
        {
            var dialog = new RemoteDialog(scale, backdrop(), Loc.Text("Пульт Android", "Android remote"), 252);
            dialog.Heading(Loc.Text("Пульт Android", "Android remote"), 17);
            var note = dialog.Note("", 53, 49);
            var status = dialog.Note("", 166, 29);
            var address = dialog.Note("", 124, 26);
            var toggle = dialog.Action("", 18, 201, 202, true);
            var close = dialog.Action(Loc.Text("Закрыть", "Close"), 232, 201, 126, false);
            close.DialogResult = DialogResult.Cancel;
            dialog.CancelButton = close;
            Action update = delegate
            {
                bool enabled = listener != null;
                var addresses = NetworkInterface.GetAllNetworkInterfaces()
                    .Where(n => n.OperationalStatus == OperationalStatus.Up && (n.NetworkInterfaceType == NetworkInterfaceType.Wireless80211
                        || n.NetworkInterfaceType == NetworkInterfaceType.Ethernet))
                    .OrderByDescending(n => n.NetworkInterfaceType == NetworkInterfaceType.Wireless80211)
                    .SelectMany(n => n.GetIPProperties().UnicastAddresses.Select(a => a.Address))
                    .Where(a => IsLocal(a) && !IPAddress.IsLoopback(a)).Select(a => a.ToString()).Distinct().ToArray();
                note.Text = enabled
                    ? Loc.Text("Откройте TrayMixer на телефоне и выберите этот ПК. Запрос появится здесь, в Windows.",
                               "Open TrayMixer on your phone and select this PC. The request will appear here in Windows.")
                    : Loc.Text("Включите пульт, чтобы подключить телефон в одной локальной сети.",
                               "Enable the remote to connect a phone on the same local network.");
                address.Text = enabled ? Environment.MachineName + (addresses.Length == 0 ? "" : "  ·  " + addresses[0]) : "";
                status.Text = startupError ?? (enabled
                    ? Loc.Text("Готов к подключению", "Ready to connect") : Loc.Text("Пульт выключен", "Remote is off"));
                toggle.Text = enabled ? Loc.Text("Отключить и сбросить", "Disable and reset") : Loc.Text("Включить пульт", "Enable remote");
            };
            toggle.Click += delegate
            {
                try
                {
                    if (listener == null) Enable();
                    else
                    {
                        using (var key = Registry.CurrentUser.CreateSubKey(Config))
                        {
                            key.DeleteValue(IdentityValue, false);
                            key.DeleteValue(LegacyIdentityValue, false);
                        }
                        Dispose();
                    }
                    startupError = null;
                }
                catch (Exception e) { startupError = e.Message; }
                update();
            };
            update();
            return dialog;
        }

        sealed class RemoteDialog : MixerSettingsDialog
        {
            readonly float scale;
            readonly Color border, muted;
            readonly Font heading, body, code;
            readonly System.Windows.Forms.Timer reveal;

            public RemoteDialog(float scale, int backdrop, string title, int height) : base(scale, backdrop)
            {
                this.scale = scale;
                Text = title;
                StartPosition = FormStartPosition.CenterScreen;
                FormBorderStyle = FormBorderStyle.FixedDialog;
                MaximizeBox = false;
                MinimizeBox = false;
                ShowInTaskbar = false;
                AutoScaleMode = AutoScaleMode.None;
                ClientSize = new Size(S(376), S(height));
                heading = new Font(Theme.FontSemi, S(22), GraphicsUnit.Pixel);
                body = new Font(Theme.FontName, S(14), GraphicsUnit.Pixel);
                code = new Font("Consolas", S(28), GraphicsUnit.Pixel);
                border = theme.Light ? Color.FromArgb(193, 193, 193) : Color.FromArgb(75, 75, 75);
                muted = theme.Light ? Color.FromArgb(85, 85, 85) : Color.FromArgb(193, 193, 193);
                reveal = new System.Windows.Forms.Timer { Interval = 15 };
                if (SystemInformation.IsMenuAnimationEnabled && !SystemInformation.HighContrast) Opacity = 0.6;
                Shown += delegate
                {
                    Native.SetForegroundWindow(Handle);
                    if (Opacity == 1) return;
                    var elapsed = System.Diagnostics.Stopwatch.StartNew();
                    reveal.Tick += delegate
                    {
                        double remaining = 1 - Math.Min(1, elapsed.Elapsed.TotalMilliseconds / 160);
                        Opacity = 1 - 0.4 * remaining * remaining * remaining;
                        if (remaining <= 0) reveal.Stop();
                    };
                    reveal.Start();
                };
            }

            public void Heading(string text, int top) { AddLabel(text, top, 32, heading, ForeColor, false); }

            public Label Note(string text, int top, int height) { return AddLabel(text, top, height, body, muted, true); }

            Label AddLabel(string text, int top, int height, Font font, Color ink, bool wrap)
            {
                var label = new RemoteLabel(wrap)
                {
                    Text = text, Font = font, ForeColor = ink, BackColor = Color.Transparent,
                    Bounds = new Rectangle(S(18), S(top), S(340), S(height))
                };
                Controls.Add(label);
                return label;
            }

            sealed class RemoteLabel : Label
            {
                readonly bool wrap;

                public RemoteLabel(bool wrap)
                {
                    this.wrap = wrap;
                    SetStyle(ControlStyles.OptimizedDoubleBuffer, true);
                }

                protected override void OnPaint(PaintEventArgs e)
                {
                    GdiText.Draw(e.Graphics, Text, Font, ForeColor, ClientRectangle, StringAlignment.Near, wrap: wrap);
                }
            }

            public void Code(string value, int top)
            {
                var field = new SettingsField(theme, scale, FieldColor, border, false)
                {
                    Text = value, AccessibleName = value, Font = code, ForeColor = theme.Accent, TabStop = false,
                    Bounds = new Rectangle(S(18), S(top), S(340), S(42))
                };
                Controls.Add(field);
            }

            public Button Action(string text, int left, int top, int width, bool primary)
            {
                var button = new SliderNameDialog.EditorButton(theme, scale, FieldColor, border, muted, primary)
                {
                    Text = text, Font = body, ForeColor = ForeColor,
                    Bounds = new Rectangle(S(left), S(top), S(width), S(34))
                };
                Controls.Add(button);
                return button;
            }

            protected override void Dispose(bool disposing)
            {
                base.Dispose(disposing);
                if (disposing) { reveal.Dispose(); heading.Dispose(); body.Dispose(); code.Dispose(); }
            }
        }
        public void Dispose()
        {
            lock (gate)
            {
                if (listener == null) return;
                listener.Stop();
                listener = null;
                foreach (var client in clients) client.Close();
                clients.Clear();
                certificate.Dispose();
                certificate = null;
                discovery.Close();
                discovery = null;
            }
        }
    }
}
