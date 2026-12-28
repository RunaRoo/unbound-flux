package fluxjvm;

import java.io.IOException;
import java.net.BindException;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicInteger;
import run.endive.runtime.HostFunction;
import run.endive.runtime.Memory;
import run.endive.wasm.types.FunctionType;
import run.endive.wasm.types.ValType;

/** The `flux_net` functions that `src/jvmcompat/transport.rs` declares. */
final class Network {
    private static final int WAITING = -1;
    private static final int ADDRESS_IN_USE = -2;
    private static final int FAILED = -3;
    /** How long accept and read wait before they answer WAITING. */
    private static final int WAIT_MILLIS = 10;
    private static final int LARGEST_READ = 1 << 16;

    private static final Map<Integer, AutoCloseable> HANDLES = new ConcurrentHashMap<>();
    private static final AtomicInteger NEXT = new AtomicInteger();

    private interface Call {
        int run(Memory memory, int[] arguments) throws IOException;
    }

    static HostFunction[] functions() {
        return new HostFunction[] {
            function("listen", 3, Network::listen),
            function("accept", 2, Network::accept),
            function("read", 3, Network::read),
            function("write", 3, Network::write),
            function("set_nodelay", 2, (memory, a) -> {
                stream(a[0]).setTcpNoDelay(a[1] != 0);
                return 0;
            }),
            new HostFunction("flux_net", "close", FunctionType.of(List.of(ValType.I32), List.of()), (instance, a) -> {
                close((int) a[0]);
                return null;
            }),
        };
    }

    private static HostFunction function(String name, int parameters, Call call) {
        var type = FunctionType.of(java.util.Collections.nCopies(parameters, ValType.I32), List.of(ValType.I32));
        return new HostFunction("flux_net", name, type, (instance, raw) -> {
            int[] arguments = new int[raw.length];
            for (int i = 0; i < raw.length; i++) arguments[i] = (int) raw[i];
            int result;
            try {
                result = call.run(instance.memory(), arguments);
            } catch (SocketTimeoutException waiting) {
                result = WAITING;
            } catch (BindException taken) {
                result = ADDRESS_IN_USE;
            } catch (IOException error) {
                result = FAILED;
            }
            return new long[] {result};
        });
    }

    private static int listen(Memory memory, int[] a) throws IOException {
        String address = new String(memory.readBytes(a[0], a[1]), StandardCharsets.UTF_8);
        int colon = address.lastIndexOf(':');
        String host = address.substring(0, colon).replace("[", "").replace("]", "");
        var listener = new ServerSocket();
        try {
            listener.bind(new InetSocketAddress(host, Integer.parseInt(address.substring(colon + 1))));
            listener.setSoTimeout(WAIT_MILLIS);
        } catch (IOException | RuntimeException error) {
            listener.close();
            throw error instanceof IOException ? (IOException) error : new IOException(error);
        }
        writeAddress(memory, a[2], (InetSocketAddress) listener.getLocalSocketAddress());
        return keep(listener);
    }

    private static int accept(Memory memory, int[] a) throws IOException {
        var listener = HANDLES.get(a[0]);
        if (!(listener instanceof ServerSocket)) throw new IOException("closed");
        Socket socket = ((ServerSocket) listener).accept();
        try {
            socket.setSoTimeout(WAIT_MILLIS);
            writeAddress(memory, a[1], (InetSocketAddress) socket.getRemoteSocketAddress());
        } catch (IOException error) {
            socket.close();
            return WAITING; // This client is gone already; the listener is fine.
        }
        return keep(socket);
    }

    private static int read(Memory memory, int[] a) throws IOException {
        byte[] buffer = new byte[Math.min(a[2], LARGEST_READ)];
        int count = stream(a[0]).getInputStream().read(buffer);
        if (count <= 0) return 0;
        memory.write(a[1], buffer, 0, count);
        return count;
    }

    private static int write(Memory memory, int[] a) throws IOException {
        stream(a[0]).getOutputStream().write(memory.readBytes(a[1], a[2]));
        return a[2];
    }

    private static Socket stream(int handle) throws IOException {
        var socket = HANDLES.get(handle);
        if (socket instanceof Socket) return (Socket) socket;
        throw new IOException("closed");
    }

    private static int keep(AutoCloseable socket) {
        int handle = NEXT.getAndIncrement();
        HANDLES.put(handle, socket);
        return handle;
    }

    private static void close(int handle) {
        var socket = HANDLES.remove(handle);
        try {
            if (socket != null) socket.close();
        } catch (Exception ignored) {
            // Closed is all that was wanted.
        }
    }

    /** IPv6 bytes (IPv4 mapped), then the port. */
    private static void writeAddress(Memory memory, int at, InetSocketAddress address) {
        byte[] ip = address.getAddress().getAddress();
        byte[] raw = new byte[18];
        if (ip.length == 4) raw[10] = raw[11] = (byte) 0xff;
        System.arraycopy(ip, 0, raw, 16 - ip.length, ip.length);
        raw[16] = (byte) (address.getPort() >> 8);
        raw[17] = (byte) address.getPort();
        memory.write(at, raw, 0, raw.length);
    }
}
