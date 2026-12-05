//go:build !cgo && (android || ios)

package scarf

import "errors"

var errMobileRequiresCgo = errors.New("scarf: android and ios require CGO_ENABLED=1")

func openSharedLib(string) (uintptr, error) {
	return 0, errMobileRequiresCgo
}

func openSelfLib() (uintptr, error) {
	return 0, errMobileRequiresCgo
}

func lookupSymbol(uintptr, string) (uintptr, error) {
	return 0, errMobileRequiresCgo
}
