// Package dlfcn isolates cgo dlopen/dlsym calls from package scarf's Plan 9
// assembly files (Go forbids import "C" in packages containing .s files).
package dlfcn
