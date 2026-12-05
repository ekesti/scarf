//go:build (linux && !scarf_static) || darwin || freebsd || netbsd

package scarf

import "github.com/ebitengine/purego"

func openSharedLib(path string) (uintptr, error) {
	return purego.Dlopen(path, purego.RTLD_NOW|purego.RTLD_LOCAL)
}

func lookupSymbol(handle uintptr, name string) (uintptr, error) {
	return purego.Dlsym(handle, name)
}
