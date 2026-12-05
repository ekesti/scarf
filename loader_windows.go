//go:build windows

package scarf

import "syscall"

var procGetModuleHandleW = syscall.NewLazyDLL("kernel32.dll").NewProc("GetModuleHandleW")

func openSharedLib(path string) (uintptr, error) {
	h, err := syscall.LoadLibrary(path)
	return uintptr(h), err
}

func openSelfLib() (uintptr, error) {
	h, _, err := procGetModuleHandleW.Call(0)
	if h == 0 {
		return 0, err
	}
	return h, nil
}

func lookupSymbol(handle uintptr, name string) (uintptr, error) {
	return syscall.GetProcAddress(syscall.Handle(handle), name)
}
