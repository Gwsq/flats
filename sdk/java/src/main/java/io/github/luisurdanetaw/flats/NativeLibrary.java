package io.github.luisurdanetaw.flats;

import java.io.IOException;
import java.io.InputStream;
import java.lang.foreign.Arena;
import java.lang.foreign.SymbolLookup;
import java.nio.file.DirectoryStream;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;

/**
 * Finds and loads the Flats C library ({@code libflats_c.so},
 * {@code libflats_c.dylib} or {@code flats_c.dll}): the {@code flats.library} system
 * property, then the {@code FLATS_LIBRARY} environment variable, then the copy
 * bundled in the jar.
 */
final class NativeLibrary {
    private static final String PREFIX = "libflats_c-";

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
        // The directory names are set by the profiles in pom.xml.
        boolean windows = os.startsWith("Windows");
        boolean mac = os.startsWith("Mac");
        String platform = windows ? "windows" : mac ? "macos" : os.toLowerCase(java.util.Locale.ROOT);
        String name = windows ? "flats_c.dll" : mac ? "libflats_c.dylib" : "libflats_c.so";
        String suffix = name.substring(name.lastIndexOf('.'));
        String resource = "native/" + platform + "-" + arch + "/" + name;
        try (InputStream in = NativeLibrary.class.getResourceAsStream(resource)) {
            if (in == null) {
                throw new UnsatisfiedLinkError("flats: this jar has no native library for " + os + " " + arch
                        + ". Build it for this machine with `cargo build --release -p flats-c`"
                        + " and set -Dflats.library=<path to " + name + ">");
            }
            // createTempFile makes it readable and writable by this user only.
            if (windows) {
                deleteLeftovers(suffix);
            }
            Path file = Files.createTempFile(PREFIX, suffix);
            try {
                Files.copy(in, file, StandardCopyOption.REPLACE_EXISTING);
                return open(file);
            } finally {
                // Linux and macOS keep a mapped file alive after its name is
                // gone. Windows won't delete a loaded library: a later run does.
                if (!windows) {
                    Files.deleteIfExists(file);
                }
            }
        } catch (IOException e) {
            throw linkError("flats: could not unpack the native library into java.io.tmpdir", e);
        }
    }

    /** Deletes the copies earlier runs unpacked; one still in use stays. */
    private static void deleteLeftovers(String suffix) throws IOException {
        Path tmp = Path.of(System.getProperty("java.io.tmpdir"));
        try (DirectoryStream<Path> files = Files.newDirectoryStream(tmp, PREFIX + "*" + suffix)) {
            for (Path file : files) {
                try {
                    Files.deleteIfExists(file);
                } catch (IOException inUse) {
                    // Another process has it loaded.
                }
            }
        }
    }

    private static SymbolLookup open(Path path) {
        try {
            // The global arena: the library is never unloaded.
            return SymbolLookup.libraryLookup(path, Arena.global());
        } catch (IllegalArgumentException e) {
            throw linkError("flats: could not load " + path + ". Check that it exists, matches this machine's"
                    + " architecture (and glibc, on Linux), and is not on a noexec mount", e);
        }
    }

    private static UnsatisfiedLinkError linkError(String message, Exception cause) {
        UnsatisfiedLinkError error = new UnsatisfiedLinkError(message + ": " + cause.getMessage());
        error.initCause(cause);
        return error;
    }
}
