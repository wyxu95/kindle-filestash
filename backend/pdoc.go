package kindle

import (
	"bytes"
	"encoding/binary"
	"io"
	"os"
	"path"
	"strings"
)

const (
	exthCDEType    = 501
	pdocScanWindow = 256 * 1024
)

var (
	exthMagic = []byte("EXTH")
	pdocTag   = []byte("PDOC")
)

func isMobiLikeBook(name string) bool {
	switch strings.ToLower(path.Ext(name)) {
	case ".azw3", ".mobi", ".azw", ".prc":
		return true
	}
	return false
}

// findEXTHCDETypeOffset locates the 4-byte EXTH 501 (cdetype) value offset inside
// a MOBI/AZW3 PalmDB header prefix. Returns (offset, current4Bytes, true) when a
// 4-byte cdetype record is present, or (0, nil, false) otherwise.
func findEXTHCDETypeOffset(head []byte) (int, []byte, bool) {
	if len(head) < 82 {
		return 0, nil, false
	}
	rec0 := int(binary.BigEndian.Uint32(head[78:82]))
	if rec0 < 0 || rec0 >= len(head) {
		return 0, nil, false
	}
	rel := bytes.Index(head[rec0:], exthMagic)
	if rel < 0 {
		return 0, nil, false
	}
	exth := rec0 + rel
	if exth+12 > len(head) {
		return 0, nil, false
	}
	count := int(binary.BigEndian.Uint32(head[exth+8 : exth+12]))
	p := exth + 12
	for i := 0; i < count; i++ {
		if p+8 > len(head) {
			return 0, nil, false
		}
		rtype := int(binary.BigEndian.Uint32(head[p : p+4]))
		rlen := int(binary.BigEndian.Uint32(head[p+4 : p+8]))
		if rlen < 8 || p+rlen > len(head) {
			return 0, nil, false
		}
		if rtype == exthCDEType {
			if rlen-8 != 4 {
				return 0, nil, false
			}
			val := make([]byte, 4)
			copy(val, head[p+8:p+12])
			return p + 8, val, true
		}
		p += rlen
	}
	return 0, nil, false
}

// patchStagedMOBIPDOC re-tags EXTH 501 (cdetype) to PDOC in place on a staged
// MOBI/AZW3 file so modern MTP/Scribe Kindles display the embedded cover and do
// not auto-remove sideloaded EBOK files. Files without EXTH 501 or already PDOC
// are left byte-for-byte untouched.
func patchStagedMOBIPDOC(f *os.File) error {
	head := make([]byte, pdocScanWindow)
	n, err := f.ReadAt(head, 0)
	if err != nil && err != io.EOF {
		return err
	}
	head = head[:n]
	off, current, ok := findEXTHCDETypeOffset(head)
	if !ok || bytes.Equal(current, pdocTag) {
		return nil
	}
	_, err = f.WriteAt(pdocTag, int64(off))
	return err
}
