//go:build cgo && unix

package scarf

import "github.com/ekesti/scarf/internal/dlfcn"

func openSharedLib(path string) (uintptr, error) {
	return dlfcn.Open(path)
}

func openSelfLib() (uintptr, error) {
	return dlfcn.OpenSelf()
}

func lookupSymbol(handle uintptr, name string) (uintptr, error) {
	return dlfcn.Sym(handle, name)
}
