package fluxjvm;

import java.io.File;
import java.nio.file.Path;
import java.security.SecureRandom;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;
import run.endive.runtime.HostFunction;
import run.endive.runtime.ImportMemory;
import run.endive.runtime.ImportValues;
import run.endive.runtime.Instance;
import run.endive.wasi.WasiExitException;
import run.endive.wasi.WasiOptions;
import run.endive.wasi.WasiPreview1;
import run.endive.wasm.types.FunctionType;
import run.endive.wasm.types.MemoryImport;
import run.endive.wasm.types.ValType;

/**
 * Runs `Program`, the class files made from a wasm32-wasip1-threads build.
 * A Rust thread is a Java thread with its own instance on the shared memory.
 * The program sees the current directory as `.`, and the drives under their names.
 */
public final class Main {
    private static final long STACK = 512L << 20;
    /** These change Endive's table of open files, which has no lock. */
    private static final List<String> CHANGES_FILES = List.of("path_open", "fd_close", "fd_renumber");
    private static final AtomicInteger THREADS = new AtomicInteger();
    private static ImportValues imports;

    public static void main(String[] arguments) throws InterruptedException {
        List<String> args = new ArrayList<>(List.of("flux"));
        args.addAll(List.of(arguments));
        var options = WasiOptions.builder().inheritSystemStreams().withArguments(args).withRandom(new SecureRandom())
                .withDirectory(".", Path.of("."));
        for (var root : File.listRoots()) {
            options.withDirectory(root.getPath().replace('\\', '/'), root.toPath());
        }
        System.getenv().forEach((name, value) -> {
            if (name.startsWith("FLUX_") || name.startsWith("RUST_")) options.withEnvironment(name, value);
        });
        options.withEnvironment("FLUX_PID", Long.toString(ProcessHandle.current().pid()));
        var wasi = WasiPreview1.builder().withOptions(options.build()).build();
        var functions = wasi.toHostFunctions();
        for (int i = 0; i < functions.length; i++) {
            String name = functions[i].name();
            if (name.equals("fd_readdir")) functions[i] = Listing.replace(functions[i], wasi);
            if (CHANGES_FILES.contains(name)) functions[i] = locked(functions[i]);
        }
        var values = ImportValues.builder()
                .addFunction(functions)
                .addFunction(Network.functions())
                .addFunction(new HostFunction("wasi", "thread-spawn",
                        FunctionType.of(List.of(ValType.I32), List.of(ValType.I32)),
                        (instance, call) -> new long[] {spawn((int) call[0])}));
        var section = Program.load().importSection();
        for (int i = 0; i < section.importCount(); i++) {
            if (section.getImport(i) instanceof MemoryImport) {
                var memory = (MemoryImport) section.getImport(i);
                values.addMemory(new ImportMemory(memory.module(), memory.name(), new PagedMemory(memory.limits())));
            }
        }
        imports = values.build();
        var main = new Thread(null, () -> run(() -> instance().exports().function("_start").apply()), "main", STACK);
        main.start();
        main.join();
        System.exit(0);
    }

    private static HostFunction locked(HostFunction function) {
        return new HostFunction(function.module(), function.name(), function.functionType(), (instance, arguments) -> {
            synchronized (imports) {
                return function.handle().apply(instance, arguments);
            }
        });
    }

    private static Instance instance() {
        return Instance.builder(Program.load()).withMachineFactory(Program::create)
                .withImportValues(imports).withStart(false).build();
    }

    private static int spawn(int argument) {
        int id = THREADS.incrementAndGet();
        var thread = new Thread(null,
                () -> run(() -> instance().exports().function("wasi_thread_start").apply(id, argument)),
                "flux-" + id, STACK);
        thread.setDaemon(true);
        thread.start();
        return id;
    }

    /** As in a native process, exit or a trap on any thread ends the program. */
    private static void run(Runnable work) {
        try {
            work.run();
        } catch (WasiExitException exit) {
            System.exit(exit.exitCode());
        } catch (Throwable error) {
            error.printStackTrace();
            Runtime.getRuntime().halt(134);
        }
    }
}
