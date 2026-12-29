package io.github.luisurdanetaw.flats;

import java.io.IOException;
import java.io.InputStream;
import java.lang.foreign.Arena;
import java.lang.foreign.SymbolLookup;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;

/**
 * Finds and loads {@code libflats_c.so}: the {@code flats.library} system
 * property, then the {@code FLATS_LIBRARY} environment variable, then the copy
 * bundled in the jar.
 */
final class NativeLibrary {
    private NativeLibrary() {}

    static SymbolLookup load() {
        String path = System.getProperty("flats.library");
        if (path == null || path.isEmpty()) {
            path = System.getenv("FLATS_LIBRARY");
        }
        if (path != null && !path.isEmpty()) {
            return open(Path.of(path).toAbsolutePath());
        }
        return loadBundled();
    }

    private static SymbolLookup loadBundled() {
        String os = System.getProperty("os.name");
        String arch = System.getProperty("os.arch");
        String resource = "native/" + os.toLowerCase(java.util.Locale.ROOT) + "-" + arch + "/libflats_c.so";
        try (InputStream in = NativeLibrary.class.getResourceAsStream(resource)) {
            if (in == null) {
                throw new UnsatisfiedLinkError("flats: this jar has no native library for " + os + " " + arch
                        + ". Flats runs on Linux only. On Linux, build the library for this architecture with"
                        + " `cargo build --release -p flats-c` and set -Dflats.library=<path to libflats_c.so>");
            }
            // createTempFile makes it readable and writable by this user only.
            Path file = Files.createTempFile("libflats_c-", ".so");
            try {
                Files.copy(in, file, StandardCopyOption.REPLACE_EXISTING);
                return open(file);
            } finally {
                // Linux keeps a mapped file alive after its name is gone.
                Files.deleteIfExists(file);
            }
        } catch (IOException e) {
            throw linkError("flats: could not unpack the native library into java.io.tmpdir", e);
        }
    }

    private static SymbolLookup open(Path path) {
        try {
            // The global arena: the library is never unloaded.
            return SymbolLookup.libraryLookup(path, Arena.global());
        } catch (IllegalArgumentException e) {
            throw linkError("flats: could not load " + path + ". Check that it exists, matches this machine's"
                    + " architecture and glibc, and is not on a noexec mount", e);
        }
    }

    private static UnsatisfiedLinkError linkError(String message, Exception cause) {
        UnsatisfiedLinkError error = new UnsatisfiedLinkError(message + ": " + cause.getMessage());
        error.initCause(cause);
        return error;
    }
}
