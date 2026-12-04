//go:build linux && (amd64 || arm64)

package runtime

import (
	"bytes"
	"compress/gzip"
	"os"
	"testing"
)

func TestExtractEmbeddedMemfd(t *testing.T) {
	raw := []byte("memfd-shared-library-payload")

	p1, err := extractEmbeddedMemfd(raw)
	if err != nil {
		t.Fatalf("extractEmbeddedMemfd(raw): %v", err)
	}
	got, err := os.ReadFile(p1)
	if err != nil || !bytes.Equal(got, raw) {
		t.Fatalf("read memfd raw = (%q, %v), want %q", got, err, raw)
	}

	var gz bytes.Buffer
	gw := gzip.NewWriter(&gz)
	if _, err := gw.Write(raw); err != nil {
		t.Fatal(err)
	}
	if err := gw.Close(); err != nil {
		t.Fatal(err)
	}
	p2, err := extractEmbeddedMemfd(gz.Bytes())
	if err != nil {
		t.Fatalf("extractEmbeddedMemfd(gzip): %v", err)
	}
	got2, err := os.ReadFile(p2)
	if err != nil || !bytes.Equal(got2, raw) {
		t.Fatalf("read memfd gzip = (%q, %v), want %q", got2, err, raw)
	}
}
