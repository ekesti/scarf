//go:build linux && !android && (amd64 || arm64)

package scarf

import (
	"bytes"
	"compress/gzip"
	"fmt"
	"io"
	"os"
	"runtime"
	"sync"
	"syscall"
	"unsafe"
)

const mfdCloexec = 1

var (
	memfdMu  sync.Mutex
	memfdFds []*os.File
)

func memfdCreateSyscall() uintptr {
	if runtime.GOARCH == "arm64" {
		return 279 // SYS_MEMFD_CREATE on linux/arm64
	}
	return 319 // SYS_MEMFD_CREATE on linux/amd64
}

func extractEmbeddedMemfd(data []byte) (string, error) {
	name := append([]byte("scarf"), 0)
	fd, _, errno := syscall.Syscall(
		memfdCreateSyscall(),
		uintptr(unsafe.Pointer(&name[0])),
		mfdCloexec,
		0,
	)
	runtime.KeepAlive(name)
	if errno != 0 {
		return "", fmt.Errorf("scarf: memfd_create: %w", errno)
	}

	f := os.NewFile(fd, "scarf-memfd")
	if isGzipData(data) {
		gz, err := gzip.NewReader(bytes.NewReader(data))
		if err != nil {
			_ = f.Close()
			return "", fmt.Errorf("scarf: decompress embedded lib into memfd: %w", err)
		}
		if _, err := io.Copy(f, gz); err != nil {
			_ = gz.Close()
			_ = f.Close()
			return "", fmt.Errorf("scarf: decompress embedded lib into memfd: %w", err)
		}
		if err := gz.Close(); err != nil {
			_ = f.Close()
			return "", fmt.Errorf("scarf: decompress embedded lib into memfd: %w", err)
		}
	} else {
		if _, err := f.Write(data); err != nil {
			_ = f.Close()
			return "", fmt.Errorf("scarf: write embedded lib into memfd: %w", err)
		}
	}
	if _, err := f.Seek(0, io.SeekStart); err != nil {
		_ = f.Close()
		return "", fmt.Errorf("scarf: seek memfd: %w", err)
	}

	// Keep the memfd open for the lifetime of the process so /proc/self/fd/<n>
	// stays valid across dlopen and symbol resolution.
	memfdMu.Lock()
	memfdFds = append(memfdFds, f)
	memfdMu.Unlock()

	return fmt.Sprintf("/proc/self/fd/%d", f.Fd()), nil
}
