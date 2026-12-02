package kindle

import (
	"bytes"
	"encoding/binary"
	"os"
	"path/filepath"
	"testing"
)

func buildSyntheticMOBI(cdeType []byte) []byte {
	// Minimal PalmDB header (86 bytes) with record 0 at offset 86, containing an EXTH table.
	rec0 := uint32(86)
	var buf bytes.Buffer
	header := make([]byte, 86)
	binary.BigEndian.PutUint32(header[78:82], rec0)
	buf.Write(header)
	// MOBI header placeholder followed by EXTH
	buf.Write(make([]byte, 32))
	buf.WriteString("EXTH")
	var recLen uint32 = 12
	var count uint32 = 1
	if cdeType == nil {
		count = 0
	} else {
		recLen = uint32(12 + 8 + len(cdeType))
	}
	_ = binary.Write(&buf, binary.BigEndian, recLen)
	_ = binary.Write(&buf, binary.BigEndian, count)
	if cdeType != nil {
		_ = binary.Write(&buf, binary.BigEndian, uint32(501))
		_ = binary.Write(&buf, binary.BigEndian, uint32(8+len(cdeType)))
		buf.Write(cdeType)
	}
	buf.WriteString("payload-data")
	return buf.Bytes()
}

func TestPatchStagedMOBIPDOC(t *testing.T) {
	dir := t.TempDir()

	// 1. EBOK gets patched in place to PDOC without altering length or trailing payload.
	ebok := buildSyntheticMOBI([]byte("EBOK"))
	p := filepath.Join(dir, "book.azw3")
	if err := os.WriteFile(p, ebok, 0600); err != nil {
		t.Fatal(err)
	}
	f, err := os.OpenFile(p, os.O_RDWR, 0)
	if err != nil {
		t.Fatal(err)
	}
	if err := patchStagedMOBIPDOC(f); err != nil {
		t.Fatal(err)
	}
	f.Close()

	got, err := os.ReadFile(p)
	if err != nil {
		t.Fatal(err)
	}
	if len(got) != len(ebok) {
		t.Fatalf("size changed: %d vs %d", len(got), len(ebok))
	}
	_, tag, ok := findEXTHCDETypeOffset(got)
	if !ok || string(tag) != "PDOC" {
		t.Fatalf("expected PDOC, got %q (ok=%v)", tag, ok)
	}
	if !bytes.HasSuffix(got, []byte("payload-data")) {
		t.Fatal("payload corrupted")
	}

	// 2. File without EXTH 501 is left untouched.
	noEXTH := buildSyntheticMOBI(nil)
	p2 := filepath.Join(dir, "legacy.prc")
	if err := os.WriteFile(p2, noEXTH, 0600); err != nil {
		t.Fatal(err)
	}
	f2, err := os.OpenFile(p2, os.O_RDWR, 0)
	if err != nil {
		t.Fatal(err)
	}
	if err := patchStagedMOBIPDOC(f2); err != nil {
		t.Fatal(err)
	}
	f2.Close()
	got2, _ := os.ReadFile(p2)
	if !bytes.Equal(got2, noEXTH) {
		t.Fatal("file without EXTH 501 was modified")
	}
}
