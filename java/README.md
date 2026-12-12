# HSPICE Waveform Parser - Java Bindings

Java API for parsing HSPICE and SPICE3/ngspice waveform files using JNA (Java Native Access).

## Requirements

- Java 11+
- Maven 3.6+
- Native library `libhspicetr0parser` in system library path

## Installation

### GitHub Release

Download and extract `hspice-java-2.0.0.zip`, then install its JAR and POM into
the local Maven repository:

```bash
mvn install:install-file \
  -Dfile=hspice-parser-2.0.0.jar \
  -DpomFile=pom.xml
```

Also download the matching `hspice-ffi-2.0.0-<target>` archive and put its
dynamic library on the JNA library path. GitHub Releases do not publish the Java
artifact to Maven Central.

### Build from Source

```bash
# Build the native library first
cd ..
cargo build -p hspice-ffi --release

# Build Java bindings
cd java
mvn clean package
```

### Add to Your Project (Maven)

```xml
<dependency>
    <groupId>com.hspice</groupId>
    <artifactId>hspice-parser</artifactId>
    <version>2.0.0</version>
</dependency>
```

## Usage

```java
import com.hspice.HspiceException;
import com.hspice.HspiceFile;

try (HspiceFile file = HspiceFile.open("simulation.tr0")) {   // .trN/.acN/.swN or SPICE3 .raw
    System.out.println(file.title() + " " + file.analysis() + " " + file.format());
    System.out.println(file.columnNames());                    // scale first

    long id = file.resolve("v(out)");
    double[] time = file.readDoubles(0, 0);
    double[] vout = file.readDoubles(0, id);

    long[] window = file.findRows(0, 1e-9, 2e-9);              // {start, count}
    double[] part = file.readDoubles(0, id, window[0], window[1]);

    file.stream(new long[] {id}, 100_000, chunk -> {
        double[] values = chunk.values(id);
    });
} catch (HspiceException e) {
    System.err.println(e.status() + ": " + e.getMessage());
}
```

AC files hold complex signals. `file.isComplex(id)` reports this, and `file.readComplex(0, id)` returns interleaved `re, im` values.

See [docs/api/java.md](../docs/api/java.md) for the full API.

## Library Path Setup

The native library must be in your system library path:

```bash
# Linux
export LD_LIBRARY_PATH=/path/to/target/release:$LD_LIBRARY_PATH

# macOS
export DYLD_LIBRARY_PATH=/path/to/target/release:$DYLD_LIBRARY_PATH

# Windows
set PATH=C:\path\to\target\release;%PATH%
```

Or set via Java property:

```bash
java -Djna.library.path=/path/to/lib -jar myapp.jar
```

## License

Apache License 2.0
