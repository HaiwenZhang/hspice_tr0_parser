# Go (cgo)

Go programs call the C API ([c_cpp.md](c_cpp.md)) through cgo. The repository has no Go module. Download the `hspice-ffi-<version>-<target>` archive for your platform from a GitHub Release, or build it yourself:

```bash
cargo build -p hspice-ffi --release      # target/release/libhspicetr0parser.a
```

Copy the library into `lib/` and `include/hspice_tr0_parser.h` into your package, then use a wrapper like the one below.

```go
package hspice

/*
#cgo CFLAGS: -I${SRCDIR}/include
#cgo linux LDFLAGS: -L${SRCDIR}/lib -lhspicetr0parser -lpthread -ldl -lm
#cgo darwin LDFLAGS: -L${SRCDIR}/lib -lhspicetr0parser -framework CoreFoundation
#include <stdlib.h>
#include "hspice_tr0_parser.h"
*/
import "C"

import (
	"fmt"
	"math"
	"unsafe"
)

// Error carries an hspice_status code and the library's message.
type Error struct {
	Status  int
	Message string
}

func (e *Error) Error() string { return fmt.Sprintf("hspice: %s (status %d)", e.Message, e.Status) }

// ErrNotFound matches errors for unknown signal names (errors.Is).
var ErrNotFound = &Error{Status: int(C.HSPICE_ERR_NOT_FOUND)}

func (e *Error) Is(target error) bool {
	t, ok := target.(*Error)
	return ok && t.Status == e.Status
}

func check(status C.hspice_status) error {
	if status == C.HSPICE_OK {
		return nil
	}
	return &Error{Status: int(status), Message: C.GoString(C.hspice_last_error())}
}

// File is an open waveform file. Column 0 is the scale.
type File struct{ ptr *C.hspice_file }

// Open parses the header of an HSPICE (binary or ASCII) or SPICE3 raw file.
func Open(path string) (*File, error) {
	cPath := C.CString(path)
	defer C.free(unsafe.Pointer(cPath))
	var ptr *C.hspice_file
	if err := check(C.hspice_open(cPath, &ptr)); err != nil {
		return nil, err
	}
	return &File{ptr: ptr}, nil
}

func (f *File) Close() {
	if f.ptr != nil {
		C.hspice_close(f.ptr)
		f.ptr = nil
	}
}

func (f *File) Analysis() string { return C.GoString(C.hspice_analysis(f.ptr)) }
func (f *File) Format() string   { return C.GoString(C.hspice_format(f.ptr)) }
func (f *File) Columns() int     { return int(C.hspice_column_count(f.ptr)) }
func (f *File) Tables() int      { return int(C.hspice_table_count(f.ptr)) }

// Name returns the name of column id.
func (f *File) Name(id int) (string, error) {
	var name *C.char
	if err := check(C.hspice_column(f.ptr, C.size_t(id), &name, nil, nil)); err != nil {
		return "", err
	}
	return C.GoString(name), nil
}

// Resolve finds a column by name ("V(OUT)" also matches HSPICE's "v(out").
func (f *File) Resolve(name string) (int, error) {
	cName := C.CString(name)
	defer C.free(unsafe.Pointer(cName))
	var id C.size_t
	if err := check(C.hspice_resolve(f.ptr, cName, &id)); err != nil {
		return 0, err
	}
	return int(id), nil
}

// Rows returns the exact number of rows of a table.
func (f *File) Rows(table int) (uint64, error) {
	var rows C.uint64_t
	err := check(C.hspice_row_count(f.ptr, C.size_t(table), &rows))
	return uint64(rows), err
}

// Read returns rows [start, start+count) of a real column; use count = math.MaxUint64 for "to the end".
func (f *File) Read(table, id int, start, count uint64) ([]float64, error) {
	if count == math.MaxUint64 {
		rows, err := f.Rows(table)
		if err != nil {
			return nil, err
		}
		count = rows - min(start, rows)
	}
	out := make([]float64, count)
	var written C.uint64_t
	var ptr *C.double
	if count > 0 {
		ptr = (*C.double)(unsafe.Pointer(&out[0]))
	}
	err := check(C.hspice_read_f64(f.ptr, C.size_t(table), C.size_t(id), C.uint64_t(start),
		C.uint64_t(count), ptr, C.uint64_t(count), &written))
	return out[:written], err
}

// Window returns the rows of a table whose scale lies in [t0, t1].
func (f *File) Window(table int, t0, t1 float64) (start, count uint64, err error) {
	var s, c C.uint64_t
	err = check(C.hspice_find_rows(f.ptr, C.size_t(table), C.double(t0), C.double(t1), &s, &c))
	return uint64(s), uint64(c), err
}

// Convert converts between formats; the output extension selects the format.
func Convert(input, output string, postVersion int) error {
	in, out := C.CString(input), C.CString(output)
	defer C.free(unsafe.Pointer(in))
	defer C.free(unsafe.Pointer(out))
	return check(C.hspice_convert(in, out, C.int(postVersion)))
}

```

Usage:

```go
f, err := hspice.Open("sim.tr0")
if err != nil {
	log.Fatal(err)
}
defer f.Close()

id, err := f.Resolve("v(out)")
if errors.Is(err, hspice.ErrNotFound) {
	log.Fatal("no such signal")
}
time, _ := f.Read(0, 0, 0, math.MaxUint64)
vout, _ := f.Read(0, id, 0, math.MaxUint64)

start, count, _ := f.Window(0, 1e-9, 2e-9)
window, _ := f.Read(0, id, start, count)
```

For files larger than memory, wrap `hspice_stream_open`, `hspice_stream_next`, `hspice_chunk_info_get`, and `hspice_chunk_values` the same way. The pointer from `hspice_chunk_values` is valid only until the next call, so copy it, for example with `unsafe.Slice` followed by `copy`. A `*File` may be used from several goroutines. A stream may not.
