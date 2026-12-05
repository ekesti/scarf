//go:build !(linux && !android && (amd64 || arm64))

package scarf

import "errors"

func extractEmbeddedMemfd([]byte) (string, error) {
	return "", errors.New("scarf: memfd fallback is only supported on linux/amd64 and linux/arm64")
}
