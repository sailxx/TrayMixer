package io.github.traymixer.remote;

import android.annotation.SuppressLint;
import android.os.SystemClock;
import android.util.Base64;

import org.json.JSONObject;

import java.io.BufferedReader;
import java.io.BufferedWriter;
import java.io.IOException;
import java.io.InputStreamReader;
import java.io.OutputStreamWriter;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.NetworkInterface;
import java.net.SocketTimeoutException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.security.cert.CertificateException;
import java.security.cert.X509Certificate;
import java.util.ArrayList;
import java.util.Enumeration;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Locale;
import java.util.function.Consumer;

import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509TrustManager;

final class RemoteConnection implements AutoCloseable {
    static final int PORT = 52715;

    static final class Pairing {
        final String address, token;
        final int port;
        final byte[] pin;

        private Pairing(String address, int port, String token, byte[] pin) {
            this.address = address;
            this.port = port;
            this.token = token;
            this.pin = pin;
        }

        static Pairing parse(String code) {
            String[] fields = code.trim().split(":", -1);
            if (fields.length != 5 || !fields[0].equals("TM2")) throw new IllegalArgumentException();
            if (!validAddress(fields[1])) throw new IllegalArgumentException();
            int port = Integer.parseInt(fields[2]);
            byte[] token = Base64.decode(fields[3], Base64.NO_WRAP);
            byte[] pin = Base64.decode(fields[4], Base64.NO_WRAP);
            if (port < 1 || port > 65535 || token.length != 48 || pin.length != 32)
                throw new IllegalArgumentException();
            return new Pairing(fields[1], port, Base64.encodeToString(token, Base64.NO_WRAP), pin);
        }
    }

    static final class PairingException extends IOException {}

    static boolean validAddress(String text) {
        String[] parts = text.split("\\.", -1);
        if (parts.length != 4) return false;
        for (String part : parts) {
            if (!part.matches("[0-9]{1,3}") || Integer.parseInt(part) > 255) return false;
        }
        return true;
    }

    record Computer(String name, String address) {}

    static List<Computer> discover() throws IOException {
        byte[] query = "TrayMixer/2 discover".getBytes(StandardCharsets.UTF_8);
        String prefix = "TrayMixer/2 ";
        var addresses = new LinkedHashMap<String, Computer>();
        try (DatagramSocket probe = new DatagramSocket()) {
            probe.setBroadcast(true);
            sendProbe(probe, query, InetAddress.getByName("255.255.255.255"));
            for (Enumeration<NetworkInterface> list = NetworkInterface.getNetworkInterfaces(); list.hasMoreElements();) {
                for (var address : list.nextElement().getInterfaceAddresses())
                    if (address.getBroadcast() != null) sendProbe(probe, query, address.getBroadcast());
            }
            long end = SystemClock.elapsedRealtime() + 1400;
            while (SystemClock.elapsedRealtime() < end) {
                probe.setSoTimeout((int) Math.max(1, end - SystemClock.elapsedRealtime()));
                DatagramPacket response = new DatagramPacket(new byte[128], 128);
                try { probe.receive(response); } catch (SocketTimeoutException e) { break; }
                String text = new String(response.getData(), 0, response.getLength(), StandardCharsets.UTF_8);
                String ip = response.getAddress().getHostAddress();
                if (response.getPort() == PORT && validAddress(ip) && text.startsWith(prefix)
                    && addresses.size() < 32)
                    addresses.put(ip, new Computer(text.substring(prefix.length()).replaceAll("\\p{Cntrl}", ""), ip));
            }
        }
        return new ArrayList<>(addresses.values());
    }

    private static void sendProbe(DatagramSocket socket, byte[] request, InetAddress address) {
        try { socket.send(new DatagramPacket(request, request.length, address, PORT)); }
        catch (IOException ignored) {} // Android may expose interfaces without a usable broadcast route.
    }

    static final class PairingAttempt implements AutoCloseable {
        private final RemoteConnection connection;
        private final String address;

        PairingAttempt(String address) {
            this.address = address;
            connection = new RemoteConnection(null);
        }

        String request(Consumer<String> showCode) throws Exception {
            byte[] pin = connection.open(address, PORT, null);
            connection.write("pair");
            byte[] commitment = Base64.decode(connection.read().getString("commitment"), Base64.NO_WRAP);
            byte[] clientNonce = new byte[32];
            new SecureRandom().nextBytes(clientNonce);
            connection.write(new JSONObject().put("nonce", encode(clientNonce)).toString());
            JSONObject reply = connection.read();
            if ("busy".equals(reply.optString("error"))) throw new PairingStatus("На ПК уже обрабатывается запрос. Попробуйте ещё раз.");
            MessageDigest hash = MessageDigest.getInstance("SHA-256");
            byte[] serverNonce = Base64.decode(reply.getString("nonce"), Base64.NO_WRAP);
            if (serverNonce.length != 32 || !MessageDigest.isEqual(commitment, hash.digest(serverNonce)))
                throw new PairingException();
            hash.update(pin);
            hash.update(serverNonce);
            long number = Integer.toUnsignedLong(ByteBuffer.wrap(hash.digest(clientNonce)).getInt());
            showCode.accept(String.format(Locale.ROOT, "%06d", number % 1000000));
            connection.socket.setSoTimeout(65_000);
            String token = connection.read().optString("token");
            if (token.isEmpty()) throw new PairingStatus("ПК отклонил запрос или время ожидания истекло.");
            String saved = "TM2:" + address + ":" + PORT + ":" + token + ":" + encode(pin);
            Pairing.parse(saved);
            return saved;
        }

        void cancel() {
            SSLSocket socket = connection.socket;
            if (socket != null) {
                // Abort the provisional session so the PC can dismiss its approval window promptly.
                try { socket.setSoLinger(true, 0); } catch (IOException ignored) {}
            }
            close();
        }

        @Override public void close() { connection.close(); }
    }

    static final class PairingStatus extends IOException {
        PairingStatus(String message) { super(message); }
    }

    private static String encode(byte[] bytes) { return Base64.encodeToString(bytes, Base64.NO_WRAP); }

    private final Pairing pairing;
    private volatile SSLSocket socket;
    private volatile boolean closed;
    private BufferedReader reader;
    private BufferedWriter writer;

    RemoteConnection(Pairing pairing) {
        this.pairing = pairing;
    }

    JSONObject exchange(JSONObject command) throws Exception {
        try {
            if (closed) throw new IOException("Connection closed");
            if (socket == null) connect();
            write(command.toString());
            return read();
        } catch (Exception e) {
            disconnect();
            throw e;
        }
    }

    private void connect() throws Exception {
        open(pairing.address, pairing.port, pairing.pin);
        write(pairing.token);
        if (!read().optBoolean("ok")) throw new PairingException();
    }

    // A provisional connection has no credential. Its certificate is first verified with the on-screen comparison.
    @SuppressLint("CustomX509TrustManager")
    private byte[] open(String address, int port, byte[] expectedPin) throws Exception {
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(null, new TrustManager[] { new X509TrustManager() {
            @Override public X509Certificate[] getAcceptedIssuers() { return new X509Certificate[0]; }
            @Override public void checkClientTrusted(X509Certificate[] chain, String authType) throws CertificateException {
                throw new CertificateException("Client certificates are unsupported");
            }
            @Override public void checkServerTrusted(X509Certificate[] chain, String authType) throws CertificateException {
                if (chain == null || chain.length == 0) throw new CertificateException("Missing PC certificate");
                try {
                    chain[0].checkValidity();
                    byte[] fingerprint = MessageDigest.getInstance("SHA-256").digest(chain[0].getEncoded());
                    if (expectedPin != null && !MessageDigest.isEqual(expectedPin, fingerprint))
                        throw new CertificateException("PC certificate changed");
                } catch (GeneralSecurityException e) {
                    throw new CertificateException(e);
                }
            }
        } }, null);
        SSLSocket next = (SSLSocket) context.getSocketFactory().createSocket();
        synchronized (this) {
            if (closed) { next.close(); throw new IOException("Connection closed"); }
            socket = next;
        }
        next.setSoTimeout(6500);
        next.setTcpNoDelay(true);
        next.connect(new InetSocketAddress(address, port), 2500);
        next.startHandshake();
        reader = new BufferedReader(new InputStreamReader(next.getInputStream(), StandardCharsets.UTF_8));
        writer = new BufferedWriter(new OutputStreamWriter(next.getOutputStream(), StandardCharsets.UTF_8));
        return MessageDigest.getInstance("SHA-256").digest(next.getSession().getPeerCertificates()[0].getEncoded());
    }

    private void write(String line) throws IOException {
        writer.write(line);
        writer.write('\n');
        writer.flush();
    }

    private JSONObject read() throws Exception {
        StringBuilder line = new StringBuilder();
        while (line.length() < 65536) {
            int character = reader.read();
            if (character < 0) throw new IOException("PC disconnected");
            if (character == '\n') return new JSONObject(line.toString());
            line.append((char) character);
        }
        throw new IOException("PC response too large");
    }

    private void disconnect() {
        SSLSocket current;
        synchronized (this) {
            current = socket;
            socket = null;
        }
        if (current != null) {
            try { current.close(); } catch (IOException ignored) {}
        }
    }

    @Override public void close() {
        closed = true;
        disconnect();
    }
}
