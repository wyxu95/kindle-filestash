//go:build linux

package kindle

import (
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestWriteDestinations(t *testing.T) {
	for _, name := range []string{"/笔记本/demo.nbk", "/edata/.notebooks/id/nbk", "/电子书/book.sdr/meta", "/edata/authorized_keys", "/koreader/plugins/test", "/extensions/notebook-filestash/data/state/config", "/landu/state/node", "/edata/emergency.sh", "/电子书/KOReader.kol"} {
		if rel, err := destination(name); err == nil {
			t.Errorf("%s unexpectedly maps to %s", name, rel)
		}
	}
	for name, want := range map[string]string{"/电子书/A.epub": "edata/documents/A.epub", "/电子书/A.kfx": "edata/documents/A.kfx", "/edata/documents/A.epub": "edata/documents/A.epub", "/edata/fonts/test.ttf": "edata/fonts/test.ttf"} {
		rel, err := destination(name)
		if err != nil || rel != want {
			t.Errorf("%s: %q, %v", name, rel, err)
		}
	}
}

type interruptedUpload struct{}

func (interruptedUpload) Read([]byte) (int, error) { return 0, io.ErrUnexpectedEOF }
func TestAtomicUpload(t *testing.T) {
	p := t.TempDir()
	dir, err := os.Open(p)
	if err != nil {
		t.Fatal(err)
	}
	defer dir.Close()
	const name = "book.mobi"
	if err := saveAtomic(dir, name, strings.NewReader("original"), true); err != nil {
		t.Fatal(err)
	}
	if err := saveAtomic(dir, name, strings.NewReader("collision"), true); err == nil {
		t.Fatal("overwrote a book")
	}
	if err := saveAtomic(dir, name, interruptedUpload{}, false); !errors.Is(err, io.ErrUnexpectedEOF) {
		t.Fatal(err)
	}
	b, err := os.ReadFile(filepath.Join(p, name))
	if err != nil || string(b) != "original" {
		t.Fatal("original lost", err)
	}
	files, _ := os.ReadDir(p)
	if len(files) != 1 {
		t.Fatal("staging file leaked")
	}
	if err := os.Symlink(name, filepath.Join(p, "link")); err != nil {
		t.Fatal(err)
	}
	if err := saveAtomic(dir, "link", strings.NewReader("unexpected"), false); err == nil {
		t.Fatal("replaced a symlink")
	}
}

func TestRemoveSidecarDir(t *testing.T) {
	p := t.TempDir()
	dir, err := os.Open(p)
	if err != nil {
		t.Fatal(err)
	}
	defer dir.Close()

	if sidecarName("My Book.kfx") != "My Book.sdr" || sidecarName("doc.pdf") != "doc.sdr" {
		t.Fatal("unexpected sidecar name")
	}

	// Real nested .sdr directory is cleaned up.
	sdr := filepath.Join(p, "My Book.sdr")
	if err := os.MkdirAll(filepath.Join(sdr, "nested"), 0755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(sdr, "nested", "odc.kdf"), []byte("cache"), 0644); err != nil {
		t.Fatal(err)
	}
	if err := removeDirTreeAt(int(dir.Fd()), "My Book.sdr", 0); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Lstat(sdr); !os.IsNotExist(err) {
		t.Fatal("sidecar dir was not removed")
	}

	// Symlink named .sdr must never be followed or delete its target.
	victim := filepath.Join(p, "victim")
	if err := os.Mkdir(victim, 0755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(victim, "keep.txt"), []byte("keep"), 0644); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(victim, filepath.Join(p, "evil.sdr")); err != nil {
		t.Fatal(err)
	}
	if err := removeDirTreeAt(int(dir.Fd()), "evil.sdr", 0); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(victim, "keep.txt")); err != nil {
		t.Fatal("symlink target was touched")
	}
}

func TestNotebookReadLocation(t *testing.T) {
	for _, tc := range []struct{ rel, base, name string }{
		{"edata/.notebooks", "/mnt/us", ".notebooks"},
		{"edata/.notebooks/new/nbk", "/mnt/us", ".notebooks/new/nbk"},
		{"edata/.notebooks/new/nbk-journal", "/mnt/us", ".notebooks/new/nbk-journal"},
		{"edata/.notebooks-other", userstore, "edata/.notebooks-other"},
		{"edata/documents/book.azw3", userstore, "edata/documents/book.azw3"},
	} {
		base, name := readLocation(tc.rel)
		if base != tc.base || name != tc.name {
			t.Errorf("%s maps to %q / %q", tc.rel, base, name)
		}
	}
}
