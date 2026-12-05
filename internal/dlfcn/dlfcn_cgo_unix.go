//go:build cgo && unix

package dlfcn

/*
#cgo linux LDFLAGS: -ldl

#include <dlfcn.h>
#include <stdint.h>
#include <stdlib.h>

static uintptr_t scarf_dlopen(const char *path, int flags) {
	return (uintptr_t)dlopen(path, flags);
}

static uintptr_t scarf_dlopen_self(int flags) {
	return (uintptr_t)dlopen(NULL, flags);
}

static uintptr_t scarf_dlsym(uintptr_t handle, const char *name) {
	return (uintptr_t)dlsym((void *)handle, name);
}
*/
import "C"

import (
	"errors"
	"unsafe"
)

func dlErrorString(fallback string) error {
	if msg := C.dlerror(); msg != nil {
		return errors.New(C.GoString(msg))
	}
	return errors.New(fallback)
}

func Open(path string) (uintptr, error) {
	cpath := C.CString(path)
	defer C.free(unsafe.Pointer(cpath))
	h := C.scarf_dlopen(cpath, C.RTLD_NOW|C.RTLD_LOCAL)
	if h == 0 {
		return 0, dlErrorString("dlopen failed")
	}
	return uintptr(h), nil
}

func OpenSelf() (uintptr, error) {
	h := C.scarf_dlopen_self(C.RTLD_NOW | C.RTLD_LOCAL)
	if h == 0 {
		return 0, dlErrorString("dlopen(NULL) failed")
	}
	return uintptr(h), nil
}

func Sym(handle uintptr, name string) (uintptr, error) {
	cname := C.CString(name)
	defer C.free(unsafe.Pointer(cname))
	sym := C.scarf_dlsym(C.uintptr_t(handle), cname)
	if sym == 0 {
		return 0, dlErrorString("symbol not found")
	}
	return uintptr(sym), nil
}
