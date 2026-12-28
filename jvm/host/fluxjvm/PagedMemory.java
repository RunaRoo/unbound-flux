package fluxjvm;

import java.lang.invoke.MethodHandles;
import java.lang.invoke.VarHandle;
import java.nio.ByteOrder;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.locks.LockSupport;
import java.util.function.BooleanSupplier;
import java.util.function.IntUnaryOperator;
import run.endive.runtime.Instance;
import run.endive.runtime.Memory;
import run.endive.wasm.types.ActiveDataSegment;
import run.endive.wasm.types.DataSegment;
import run.endive.wasm.types.MemoryLimits;
import run.endive.wasm.types.PassiveDataSegment;

/**
 * The program's memory: up to the 4 GB a 32-bit address reaches (Endive's own
 * stops at 2 GB), taken from the Java heap piece by piece as the program
 * grows. Its limit is therefore the heap's, -Xmx. Addresses are unsigned.
 */
final class PagedMemory implements Memory {
    /** 256 KB: small enough to be ordinary objects for every garbage collector. */
    private static final int SHIFT = 18;
    private static final int SIZE = 1 << SHIFT;
    private static final int MASK = SIZE - 1;
    private static final int PAGES_PER_CHUNK = SIZE / PAGE_SIZE;

    private static final VarHandle SHORT = view(short[].class);
    private static final VarHandle INT = view(int[].class);
    private static final VarHandle LONG = view(long[].class);
    private static final VarHandle FLOAT = view(float[].class);
    private static final VarHandle DOUBLE = view(double[].class);
    /**
     * Newer Java versions have no atomic access to numbers in a byte array.
     * There every atomic operation takes the lock of its word (the defaults
     * of Memory); the two ways must not be mixed.
     */
    private static final boolean ATOMIC = INT.isAccessModeSupported(VarHandle.AccessMode.COMPARE_AND_SET)
            && LONG.isAccessModeSupported(VarHandle.AccessMode.COMPARE_AND_SET);

    private final MemoryLimits limits;
    private final byte[][] chunks;
    private volatile int pages;
    private DataSegment[] segments = {};
    private final Object[] locks = new Object[1024];
    private final List<List<Waiter>> waiting = new ArrayList<>();

    private static final class Waiter {
        final int address;
        final Thread thread = Thread.currentThread();
        volatile boolean woken;

        Waiter(int address) { this.address = address; }
    }

    PagedMemory(MemoryLimits limits) {
        this.limits = limits;
        chunks = new byte[(limits.maximumPages() + PAGES_PER_CHUNK - 1) / PAGES_PER_CHUNK][];
        for (int i = 0; i < locks.length; i++) locks[i] = new Object();
        for (int i = 0; i < 256; i++) waiting.add(new ArrayList<>());
        if (grow(limits.initialPages()) < 0) throw new OutOfMemoryError("the Java heap is too small (-Xmx)");
    }

    private static VarHandle view(Class<?> type) {
        return MethodHandles.byteArrayViewVarHandle(type, ByteOrder.LITTLE_ENDIAN);
    }

    private byte[] chunk(int address) { return chunks[address >>> SHIFT]; }

    @Override public int pages() { return pages; }
    @Override public int initialPages() { return limits.initialPages(); }
    @Override public int maximumPages() { return limits.maximumPages(); }
    @Override public boolean shared() { return limits.shared(); }

    @Override public synchronized int grow(int more) {
        int before = pages;
        if (more < 0 || more > limits.maximumPages() - before) return -1;
        int first = (before + PAGES_PER_CHUNK - 1) / PAGES_PER_CHUNK;
        int end = (before + more + PAGES_PER_CHUNK - 1) / PAGES_PER_CHUNK;
        try {
            for (int i = first; i < end; i++) chunks[i] = new byte[SIZE];
        } catch (OutOfMemoryError full) {
            Arrays.fill(chunks, first, end, null);
            System.err.println("The Java heap is full: " + (before >> 4) + " MB in use by Flux. Start java with a larger -Xmx.");
            return -1;
        }
        pages = before + more;
        return before;
    }

    // --- plain access; a value across two chunks goes byte by byte ---

    @Override public byte read(int a) { return chunk(a)[a & MASK]; }

    @Override public short readShort(int a) {
        int at = a & MASK;
        return at <= SIZE - 2 ? (short) SHORT.get(chunk(a), at) : (short) slowRead(a, 2);
    }

    @Override public int readInt(int a) {
        int at = a & MASK;
        return at <= SIZE - 4 ? (int) INT.get(chunk(a), at) : (int) slowRead(a, 4);
    }

    @Override public long readLong(int a) {
        int at = a & MASK;
        return at <= SIZE - 8 ? (long) LONG.get(chunk(a), at) : slowRead(a, 8);
    }

    @Override public float readFloat(int a) {
        int at = a & MASK;
        return at <= SIZE - 4 ? (float) FLOAT.get(chunk(a), at) : Float.intBitsToFloat((int) slowRead(a, 4));
    }

    @Override public double readDouble(int a) {
        int at = a & MASK;
        return at <= SIZE - 8 ? (double) DOUBLE.get(chunk(a), at) : Double.longBitsToDouble(slowRead(a, 8));
    }

    @Override public long readU16(int a) { return readShort(a) & 0xffffL; }
    @Override public long readF32(int a) { return readInt(a); }
    @Override public long readF64(int a) { return readLong(a); }

    private long slowRead(int a, int length) {
        long value = 0;
        for (int i = 0; i < length; i++) value |= (read(a + i) & 0xffL) << (8 * i);
        return value;
    }

    @Override public void writeByte(int a, byte value) { chunk(a)[a & MASK] = value; }

    @Override public void writeShort(int a, short value) {
        int at = a & MASK;
        if (at <= SIZE - 2) SHORT.set(chunk(a), at, value); else slowWrite(a, value, 2);
    }

    @Override public void writeI32(int a, int value) {
        int at = a & MASK;
        if (at <= SIZE - 4) INT.set(chunk(a), at, value); else slowWrite(a, value, 4);
    }

    @Override public void writeLong(int a, long value) {
        int at = a & MASK;
        if (at <= SIZE - 8) LONG.set(chunk(a), at, value); else slowWrite(a, value, 8);
    }

    @Override public void writeF32(int a, float value) {
        int at = a & MASK;
        if (at <= SIZE - 4) FLOAT.set(chunk(a), at, value); else slowWrite(a, Float.floatToRawIntBits(value), 4);
    }

    @Override public void writeF64(int a, double value) {
        int at = a & MASK;
        if (at <= SIZE - 8) DOUBLE.set(chunk(a), at, value); else slowWrite(a, Double.doubleToRawLongBits(value), 8);
    }

    private void slowWrite(int a, long value, int length) {
        for (int i = 0; i < length; i++) writeByte(a + i, (byte) (value >>> (8 * i)));
    }

    // --- whole ranges; lengths are unsigned too ---

    @Override public byte[] readBytes(int a, int length) {
        byte[] out = new byte[length];
        for (int done = 0; done < length;) {
            int step = Math.min(length - done, SIZE - (a + done & MASK));
            System.arraycopy(chunk(a + done), a + done & MASK, out, done, step);
            done += step;
        }
        return out;
    }

    @Override public void write(int a, byte[] data, int from, int length) {
        for (int done = 0; done < length;) {
            int step = Math.min(length - done, SIZE - (a + done & MASK));
            System.arraycopy(data, from + done, chunk(a + done), a + done & MASK, step);
            done += step;
        }
    }

    @Override public void fill(byte value, int from, int end) {
        for (long left = end - from & 0xffffffffL; left > 0;) {
            int step = (int) Math.min(left, SIZE - (from & MASK));
            Arrays.fill(chunk(from), from & MASK, (from & MASK) + step, value);
            from += step;
            left -= step;
        }
    }

    @Override public void copy(int to, int from, int length) {
        long left = length & 0xffffffffL;
        if ((to - from & 0xffffffffL) >= left) {
            while (left > 0) {
                int step = (int) Math.min(left, SIZE - Math.max(to & MASK, from & MASK));
                System.arraycopy(chunk(from), from & MASK, chunk(to), to & MASK, step);
                to += step;
                from += step;
                left -= step;
            }
            return;
        }
        // The target begins inside the source: from the end backwards.
        to += length;
        from += length;
        while (left > 0) {
            int step = (int) Math.min(left, Math.min((to - 1 & MASK) + 1, (from - 1 & MASK) + 1));
            to -= step;
            from -= step;
            left -= step;
            System.arraycopy(chunk(from), from & MASK, chunk(to), to & MASK, step);
        }
    }

    @Override public void zero() {
        for (byte[] chunk : chunks) if (chunk != null) Arrays.fill(chunk, (byte) 0);
    }

    // --- data segments: a program with threads has passive ones only ---

    @Override public void initialize(Instance instance, DataSegment[] segments) {
        for (var segment : segments) {
            if (segment instanceof ActiveDataSegment) throw new UnsupportedOperationException("active data segment");
        }
        this.segments = segments;
    }

    @Override public void initialize(Instance instance, DataSegment[] segments, int memory) { initialize(instance, segments); }

    @Override public void initPassiveSegment(int segment, int to, int from, int length) {
        write(to, segments[segment].data(), from, length);
    }

    @Override public void drop(int segment) { segments[segment] = PassiveDataSegment.EMPTY; }

    // --- threads waiting for each other ---

    private List<Waiter> waitingAt(int address) { return waiting.get((address >>> 2) * 0x9E3779B1 >>> 24); }

    private int waitOn(int address, BooleanSupplier unchanged, long nanos) {
        var list = waitingAt(address);
        Waiter self;
        synchronized (list) {
            if (!unchanged.getAsBoolean()) return 1;
            self = new Waiter(address);
            list.add(self);
        }
        long end = System.nanoTime() + nanos;
        while (!self.woken) {
            if (nanos < 0) {
                LockSupport.park(this);
                continue;
            }
            long left = end - System.nanoTime();
            if (left > 0) {
                LockSupport.parkNanos(this, left);
                continue;
            }
            synchronized (list) {
                if (list.remove(self)) return 2;
            }
        }
        return 0;
    }

    @Override public int waitOn(int address, int expected, long nanos) {
        return waitOn(address, () -> atomicReadInt(address) == expected, nanos);
    }

    @Override public int waitOn(int address, long expected, long nanos) {
        return waitOn(address, () -> atomicReadLong(address) == expected, nanos);
    }

    /** Wakes the longest waiting first; a negative count (unsigned) means all. */
    @Override public int notify(int address, int count) {
        var list = waitingAt(address);
        int woken = 0;
        synchronized (list) {
            for (var each = list.iterator(); each.hasNext() && woken != count;) {
                var waiter = each.next();
                if (waiter.address != address) continue;
                each.remove();
                waiter.woken = true;
                LockSupport.unpark(waiter.thread);
                woken++;
            }
        }
        return woken;
    }

    @Override public Object lock(int address) { return locks[(address >>> 3) * 0x9E3779B1 >>> 22]; }

    // --- atomic access (always aligned, so never across two chunks) ---

    @Override public int atomicReadInt(int a) {
        return ATOMIC ? (int) INT.getVolatile(chunk(a), a & MASK) : Memory.super.atomicReadInt(a);
    }
    @Override public void atomicWriteInt(int a, int v) {
        if (ATOMIC) INT.setVolatile(chunk(a), a & MASK, v); else Memory.super.atomicWriteInt(a, v);
    }
    @Override public int atomicAddInt(int a, int v) {
        return ATOMIC ? (int) INT.getAndAdd(chunk(a), a & MASK, v) : Memory.super.atomicAddInt(a, v);
    }
    @Override public int atomicAndInt(int a, int v) {
        return ATOMIC ? (int) INT.getAndBitwiseAnd(chunk(a), a & MASK, v) : Memory.super.atomicAndInt(a, v);
    }
    @Override public int atomicOrInt(int a, int v) {
        return ATOMIC ? (int) INT.getAndBitwiseOr(chunk(a), a & MASK, v) : Memory.super.atomicOrInt(a, v);
    }
    @Override public int atomicXorInt(int a, int v) {
        return ATOMIC ? (int) INT.getAndBitwiseXor(chunk(a), a & MASK, v) : Memory.super.atomicXorInt(a, v);
    }
    @Override public int atomicXchgInt(int a, int v) {
        return ATOMIC ? (int) INT.getAndSet(chunk(a), a & MASK, v) : Memory.super.atomicXchgInt(a, v);
    }
    @Override public int atomicCmpxchgInt(int a, int expected, int v) {
        return ATOMIC ? (int) INT.compareAndExchange(chunk(a), a & MASK, expected, v) : Memory.super.atomicCmpxchgInt(a, expected, v);
    }

    @Override public long atomicReadLong(int a) {
        return ATOMIC ? (long) LONG.getVolatile(chunk(a), a & MASK) : Memory.super.atomicReadLong(a);
    }
    @Override public void atomicWriteLong(int a, long v) {
        if (ATOMIC) LONG.setVolatile(chunk(a), a & MASK, v); else Memory.super.atomicWriteLong(a, v);
    }
    @Override public long atomicAddLong(int a, long v) {
        return ATOMIC ? (long) LONG.getAndAdd(chunk(a), a & MASK, v) : Memory.super.atomicAddLong(a, v);
    }
    @Override public long atomicAndLong(int a, long v) {
        return ATOMIC ? (long) LONG.getAndBitwiseAnd(chunk(a), a & MASK, v) : Memory.super.atomicAndLong(a, v);
    }
    @Override public long atomicOrLong(int a, long v) {
        return ATOMIC ? (long) LONG.getAndBitwiseOr(chunk(a), a & MASK, v) : Memory.super.atomicOrLong(a, v);
    }
    @Override public long atomicXorLong(int a, long v) {
        return ATOMIC ? (long) LONG.getAndBitwiseXor(chunk(a), a & MASK, v) : Memory.super.atomicXorLong(a, v);
    }
    @Override public long atomicXchgLong(int a, long v) {
        return ATOMIC ? (long) LONG.getAndSet(chunk(a), a & MASK, v) : Memory.super.atomicXchgLong(a, v);
    }
    @Override public long atomicCmpxchgLong(int a, long expected, long v) {
        return ATOMIC ? (long) LONG.compareAndExchange(chunk(a), a & MASK, expected, v) : Memory.super.atomicCmpxchgLong(a, expected, v);
    }

    /** Changes `mask` bits inside the int around `a`; returns what they were. */
    private int inside(int a, int mask, IntUnaryOperator change) {
        int shift = 8 * (a & 3);
        while (true) {
            int whole = atomicReadInt(a & ~3);
            int before = whole >>> shift & mask;
            int next = whole & ~(mask << shift) | (change.applyAsInt(before) & mask) << shift;
            if (atomicCmpxchgInt(a & ~3, whole, next) == whole) return before;
        }
    }

    @Override public short atomicReadShort(int a) {
        return ATOMIC ? (short) (atomicReadInt(a & ~3) >>> 8 * (a & 3)) : Memory.super.atomicReadShort(a);
    }
    @Override public void atomicWriteShort(int a, short v) {
        if (ATOMIC) inside(a, 0xffff, old -> v); else Memory.super.atomicWriteShort(a, v);
    }
    @Override public short atomicAddShort(int a, short v) {
        return ATOMIC ? (short) inside(a, 0xffff, old -> old + v) : Memory.super.atomicAddShort(a, v);
    }
    @Override public short atomicAndShort(int a, short v) {
        return ATOMIC ? (short) inside(a, 0xffff, old -> old & v) : Memory.super.atomicAndShort(a, v);
    }
    @Override public short atomicOrShort(int a, short v) {
        return ATOMIC ? (short) inside(a, 0xffff, old -> old | v) : Memory.super.atomicOrShort(a, v);
    }
    @Override public short atomicXorShort(int a, short v) {
        return ATOMIC ? (short) inside(a, 0xffff, old -> old ^ v) : Memory.super.atomicXorShort(a, v);
    }
    @Override public short atomicXchgShort(int a, short v) {
        return ATOMIC ? (short) inside(a, 0xffff, old -> v) : Memory.super.atomicXchgShort(a, v);
    }
    @Override public short atomicCmpxchgShort(int a, short expected, short v) {
        return ATOMIC ? (short) inside(a, 0xffff, old -> (short) old == expected ? v : old) : Memory.super.atomicCmpxchgShort(a, expected, v);
    }

    @Override public byte atomicReadByte(int a) {
        return ATOMIC ? (byte) (atomicReadInt(a & ~3) >>> 8 * (a & 3)) : Memory.super.atomicReadByte(a);
    }
    @Override public void atomicWriteByte(int a, byte v) {
        if (ATOMIC) inside(a, 0xff, old -> v); else Memory.super.atomicWriteByte(a, v);
    }
    @Override public byte atomicAddByte(int a, byte v) {
        return ATOMIC ? (byte) inside(a, 0xff, old -> old + v) : Memory.super.atomicAddByte(a, v);
    }
    @Override public byte atomicAndByte(int a, byte v) {
        return ATOMIC ? (byte) inside(a, 0xff, old -> old & v) : Memory.super.atomicAndByte(a, v);
    }
    @Override public byte atomicOrByte(int a, byte v) {
        return ATOMIC ? (byte) inside(a, 0xff, old -> old | v) : Memory.super.atomicOrByte(a, v);
    }
    @Override public byte atomicXorByte(int a, byte v) {
        return ATOMIC ? (byte) inside(a, 0xff, old -> old ^ v) : Memory.super.atomicXorByte(a, v);
    }
    @Override public byte atomicXchgByte(int a, byte v) {
        return ATOMIC ? (byte) inside(a, 0xff, old -> v) : Memory.super.atomicXchgByte(a, v);
    }
    @Override public byte atomicCmpxchgByte(int a, byte expected, byte v) {
        return ATOMIC ? (byte) inside(a, 0xff, old -> (byte) old == expected ? v : old) : Memory.super.atomicCmpxchgByte(a, expected, v);
    }
}
