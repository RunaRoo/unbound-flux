package fluxjvm;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;
import run.endive.runtime.ByteArrayMemory;
import run.endive.runtime.HostFunction;
import run.endive.runtime.Memory;
import run.endive.wasi.WasiPreview1;
import run.endive.wasm.types.MemoryLimits;

/**
 * `fd_readdir` that lists a folder once. A program reads a folder in small
 * pieces, and Endive lists it from the start for each of them: 4000 files
 * (a world's sectors) took 20 seconds.
 */
final class Listing {
    private static final int PAGE = 65536;
    /** Entry: next cookie (8), inode (8), name length (4), type (4), name. */
    private static final int HEADER = 24;
    private static final Map<Integer, Listing> OPEN = new ConcurrentHashMap<>();

    private final byte[] entries;
    private final List<Integer> starts = new ArrayList<>();

    static HostFunction replace(HostFunction original, WasiPreview1 wasi) {
        return new HostFunction(original.module(), original.name(), original.functionType(), (instance, a) ->
                new long[] {read(wasi, instance.memory(), (int) a[0], (int) a[1], (int) a[2], a[3], (int) a[4])});
    }

    private static int read(WasiPreview1 wasi, Memory memory, int folder, int buffer, int length, long cookie, int used) {
        var listing = OPEN.get(folder);
        if (cookie == 0 || listing == null) {
            for (int pages = 16; ; pages *= 4) {
                var scratch = new ByteArrayMemory(new MemoryLimits(pages, pages));
                int room = pages * PAGE - 8;
                int error = wasi.fdReaddir(scratch, folder, 8, room, 0, 0);
                if (error != 0) return error;
                int size = scratch.readInt(0);
                if (size < room) {
                    listing = new Listing(scratch.readBytes(8, size));
                    break;
                }
            }
            OPEN.put(folder, listing);
        }
        int start = cookie < listing.starts.size() ? listing.starts.get((int) cookie) : listing.entries.length;
        int size = Math.min(length, listing.entries.length - start);
        memory.write(buffer, listing.entries, start, size);
        memory.writeI32(used, size);
        if (size < length) OPEN.remove(folder); // That was the end.
        return 0;
    }

    private Listing(byte[] entries) {
        this.entries = entries;
        var data = ByteBuffer.wrap(entries).order(ByteOrder.LITTLE_ENDIAN);
        for (int at = 0; at < entries.length; at += HEADER + data.getInt(at + 16)) starts.add(at);
    }
}
