//go:build cgo && unix

package dlfcn

/*
#cgo linux LDFLAGS: -ldl

#include <dlfcn.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static char *scarf_copy_dlerror(void) {
	const char *e = dlerror();
	if (e == NULL) {
		return NULL;
	}
	return strdup(e);
}

static uintptr_t scarf_dlopen(const char *path, int flags, char **err_out) {
	dlerror();
	void *h = dlopen(path, flags);
	if (h == NULL && err_out != NULL) {
		*err_out = scarf_copy_dlerror();
	}
	return (uintptr_t)h;
}

static uintptr_t scarf_dlopen_self(int flags, char **err_out) {
	dlerror();
	void *h = dlopen(NULL, flags);
	if (h == NULL && err_out != NULL) {
		*err_out = scarf_copy_dlerror();
	}
	return (uintptr_t)h;
}

static uintptr_t scarf_dlsym(uintptr_t handle, const char *name, char **err_out) {
	dlerror();
	void *sym = dlsym((void *)handle, name);
	if (sym == NULL && err_out != NULL) {
		*err_out = scarf_copy_dlerror();
	}
	return (uintptr_t)sym;
}
*/
import "C"

import (
	"errors"
	"unsafe"
)

func takeError(cErr *C.char, fallback string) error {
	if cErr != nil {
		defer C.free(unsafe.Pointer(cErr))
		return errors.New(C.GoString(cErr))
	}
	return errors.New(fallback)
}

func Open(path string) (uintptr, error) {
	cpath := C.CString(path)
	defer C.free(unsafe.Pointer(cpath))
	var cErr *C.char
	h := C.scarf_dlopen(cpath, C.RTLD_NOW|C.RTLD_LOCAL, &cErr)
	if h == 0 {
		return 0, takeError(cErr, "dlopen failed")
	}
	return uintptr(h), nil
}

func OpenSelf() (uintptr, error) {
	var cErr *C.char
	h := C.scarf_dlopen_self(C.RTLD_NOW|C.RTLD_LOCAL, &cErr)
	if h == 0 {
		return 0, takeError(cErr, "dlopen(NULL) failed")
	}
	return uintptr(h), nil
}

func Sym(handle uintptr, name string) (uintptr, error) {
	cname := C.CString(name)
	defer C.free(unsafe.Pointer(cname))
	var cErr *C.char
	sym := C.scarf_dlsym(C.uintptr_t(handle), cname, &cErr)
	if sym == 0 {
		return 0, takeError(cErr, "symbol not found")
	}
	return uintptr(sym), nil
}
