//go:build linux

package kindle

import (
	"archive/zip"
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"io"
	"os"
	"os/exec"
	"path"
	"strings"
	"sync"
	"time"

	. "github.com/mickael-kerjean/filestash/server/common"
	"golang.org/x/sys/unix"
)

const docs = "edata/documents"
const rec = docs + "/Recordings"

// Apply the same rules to the full storage path and its shortcuts. In
// particular, never allow writes through this web service to software, keys,
// system-managed notebook backing files or executable library launchers.
func dataPath(rel string) bool {
	if rel == "." || !physicalAllowed(rel) {
		return false
	}
	parts := strings.Split(strings.ToLower(rel), "/")
	switch parts[0] {
	case "extensions", "koreader", "ko-library", "landu", "ssh", "lost+found", "update.bin.tmp.partial":
		return false
	}
	if parts[0] == "edata" && len(parts) > 1 {
		switch parts[1] {
		case "kmc", "mkk", "libkh", "extensions", "koreader", "mrpackages", "update.bin.tmp.partial", "jailbreak.txt", "root_once":
			return false
		}
	}
	for _, name := range parts {
		if name == ".notebooks" || strings.HasSuffix(name, ".sdr") {
			return false
		}
		switch path.Ext(name) {
		case ".sh", ".lua", ".jar", ".kol", ".azw2", ".run_emergency", ".run_hotfix", ".run_persistence", ".bin", ".so":
			return false
		}
	}
	return true
}
func inside(rel, dir string) bool { return rel == dir || strings.HasPrefix(rel, dir+"/") }

func writableDirectory(p string) bool {
	p = path.Clean("/" + p)
	if inside(p, "/录音") {
		_, e := recordingDir(p)
		return e == nil
	}
	return !shortcut(p) && dataPath(rawRel(p))
}

// Resolve a displayed recording group back to its stable notebook/page IDs.
func recordingDir(p string) (string, error) {
	m, e := catalog()
	if e != nil {
		return "", e
	}
	for name, item := range m {
		if path.Dir(name) == p && item.root == recordings {
			return path.Join(rec, path.Dir(item.rel)), nil
		}
	}
	return "", ErrPermissionDenied
}

func destination(p string) (string, error) {
	p = path.Clean("/" + p)
	if shortcut(p) {
		if !inside(p, "/录音") || !strings.EqualFold(path.Ext(p), ".wav") {
			return "", ErrPermissionDenied
		}
		dir, e := recordingDir(path.Dir(p))
		if e != nil {
			return "", e
		}
		p = "/" + path.Join(dir, path.Base(p))
	}
	rel := rawRel(p)
	if !dataPath(rel) || !strings.Contains(rel, "/") || rel == docs || rel == rec {
		return "", ErrPermissionDenied
	}
	return rel, nil
}

func book(rel string) bool { return inside(rel, docs) && !inside(rel, rec) }
func bookFormat(name string) bool {
	switch strings.ToLower(path.Ext(name)) {
	case ".epub", ".azw", ".azw3", ".mobi", ".prc", ".pdf", ".txt", ".kfx":
		return true
	}
	return false
}

// stageTemp writes src into a hidden temporary file in dir, optionally patches
// EXTH 501 (EBOK -> PDOC) in place, syncs it, and returns the temporary filename.
// Caller is responsible for unlinking tmp if commit fails.
func stageTemp(dir *os.File, src io.Reader, patchPDOC bool) (string, error) {
	fd := int(dir.Fd())
	var nonce [12]byte
	if _, e := rand.Read(nonce[:]); e != nil {
		return "", e
	}
	tmp := ".filestash-" + hex.EncodeToString(nonce[:])
	n, e := unix.Openat(fd, tmp, unix.O_RDWR|unix.O_CREAT|unix.O_EXCL|unix.O_CLOEXEC, 0600)
	if e != nil {
		return "", e
	}
	f := os.NewFile(uintptr(n), tmp)
	_, e = io.Copy(f, src)
	if e == nil && patchPDOC {
		e = patchStagedMOBIPDOC(f)
	}
	if e == nil {
		e = f.Chmod(0664)
	}
	if e == nil {
		e = f.Sync()
	}
	closeErr := f.Close()
	if e != nil {
		_ = unix.Unlinkat(fd, tmp, 0)
		return "", e
	}
	if closeErr != nil {
		_ = unix.Unlinkat(fd, tmp, 0)
		return "", closeErr
	}
	return tmp, nil
}

// commitStaged atomically publishes tmp as name inside dir.
// RENAME_NOREPLACE prevents overwriting an existing book, including under races.
func commitStaged(dir *os.File, tmp, name string, noReplace bool) error {
	fd := int(dir.Fd())
	var st unix.Stat_t
	e := unix.Fstatat(fd, name, &st, unix.AT_SYMLINK_NOFOLLOW)
	if e == nil && (st.Mode&unix.S_IFMT != unix.S_IFREG || st.Nlink != 1) {
		return ErrPermissionDenied
	}
	if e != nil && !errors.Is(e, unix.ENOENT) {
		return e
	}
	if noReplace {
		e = unix.Renameat2(fd, tmp, fd, name, unix.RENAME_NOREPLACE)
		if errors.Is(e, unix.EEXIST) {
			return ErrConflict
		}
		return e
	}
	return unix.Renameat(fd, tmp, fd, name)
}

func saveAtomic(dir *os.File, name string, src io.Reader, noReplace bool) error {
	tmp, e := stageTemp(dir, src, false)
	if e != nil {
		return e
	}
	if e = commitStaged(dir, tmp, name, noReplace); e != nil {
		_ = unix.Unlinkat(int(dir.Fd()), tmp, 0)
		return e
	}
	return nil
}

var bookChanges sync.Mutex

// Use the backing ext4 directory for atomic book publication. Use the public
// Kindle mount for deletion notifications and for ordinary recording writes.
func writeParent(rel string, publishBook bool) (*os.File, error) {
	if inside(rel, docs) && !publishBook {
		return openUnder("/mnt/us/documents", path.Dir(strings.TrimPrefix(rel, docs+"/")))
	}
	return openPhysical(path.Dir(rel))
}

// stageEPUB converts an uploaded EPUB on-device (fallback for non-browser clients)
// and stages the resulting PDOC AZW3 in dir without holding bookChanges.
func stageEPUB(dir *os.File, name string, src io.Reader) (string, string, error) {
	stage, e := os.MkdirTemp(app+"/data/cache", "epub-")
	if e != nil {
		return "", "", e
	}
	defer os.RemoveAll(stage)
	// Preserve the filename for the converter's fallback book title.
	in := path.Join(stage, name)
	f, e := os.OpenFile(in, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
	if e != nil {
		return "", "", e
	}
	_, e = io.Copy(f, src)
	cerr := f.Close()
	if e != nil {
		return "", "", e
	}
	if cerr != nil {
		return "", "", cerr
	}
	z, e := zip.OpenReader(in)
	if e != nil {
		return "", "", NewError("Invalid EPUB archive", 400)
	}
	var total uint64
	for _, entry := range z.File {
		if entry.UncompressedSize64 > (256<<20)-total {
			z.Close()
			return "", "", NewError("Expanded EPUB exceeds 256 MiB", 413)
		}
		total += entry.UncompressedSize64
	}
	z.Close()
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Minute)
	defer cancel()
	// The separate -- argument protects filenames beginning with a dash.
	if e = exec.CommandContext(ctx, app+"/kindle-cli", "--no-push", "--out-dir", stage, "--", in).Run(); e != nil {
		return "", "", NewError("Could not convert EPUB to AZW3", 422)
	}
	out := strings.TrimSuffix(name, path.Ext(name)) + ".azw3"
	file, e := os.Open(path.Join(stage, out))
	if e != nil {
		return "", "", e
	}
	defer file.Close()
	info, e := file.Stat()
	if e != nil {
		return "", "", e
	}
	if info.Size() == 0 {
		return "", "", ErrNotValid
	}
	tmp, e := stageTemp(dir, file, false)
	if e != nil {
		return "", "", e
	}
	return tmp, out, nil
}

func (backend) Save(p string, src io.Reader) error {
	rel, e := destination(p)
	if e != nil {
		return e
	}
	if book(rel) && !bookFormat(rel) {
		return NewError("Unsupported Kindle book format", 415)
	}
	dir, e := writeParent(rel, book(rel))
	if e != nil {
		return e
	}
	defer dir.Close()
	name := path.Base(rel)
	if !book(rel) {
		return saveAtomic(dir, name, src, false)
	}

	// Determine final filename and fail fast on collision before reading/converting.
	isEPUB := strings.EqualFold(path.Ext(name), ".epub")
	finalName := name
	finalRel := rel
	if isEPUB {
		finalName = strings.TrimSuffix(name, path.Ext(name)) + ".azw3"
		finalRel = strings.TrimSuffix(rel, path.Ext(rel)) + ".azw3"
	}
	var existing unix.Stat_t
	if e = unix.Fstatat(int(dir.Fd()), finalName, &existing, unix.AT_SYMLINK_NOFOLLOW); e == nil {
		return ErrConflict
	} else if !errors.Is(e, unix.ENOENT) {
		return e
	}

	// Stage upload (and any conversion / PDOC patching) outside the global book mutex.
	var tmp string
	if isEPUB {
		tmp, finalName, e = stageEPUB(dir, name, src)
	} else {
		tmp, e = stageTemp(dir, src, isMobiLikeBook(name))
	}
	if e != nil {
		return e
	}

	bookChanges.Lock()
	defer bookChanges.Unlock()
	if e = commitStaged(dir, tmp, finalName, true); e != nil {
		_ = unix.Unlinkat(int(dir.Fd()), tmp, 0)
		return e
	}
	native := "/mnt/us/documents/" + strings.TrimPrefix(finalRel, docs+"/")
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
	defer cancel()
	_ = exec.CommandContext(ctx, "/usr/bin/lipc-set-prop", "com.lab126.scanner", "reScanFile", native).Run()
	// Always confirm the book actually entered Kindle's content catalog.
	return awaitCatalog(native, true)
}

func awaitCatalog(native string, want bool) error {
	q := "SELECT EXISTS(SELECT 1 FROM Entries WHERE p_location='" + strings.ReplaceAll(native, "'", "''") + "')"
	timeout := 5 * time.Second
	if want {
		timeout = 10 * time.Second
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	expected := "0"
	if want {
		expected = "1"
	}
	for {
		data, err := exec.CommandContext(ctx, "/usr/bin/sqlite3", "-readonly", "/var/local/cc.db", q).Output()
		if err == nil && strings.TrimSpace(string(data)) == expected {
			return nil
		}
		select {
		case <-ctx.Done():
			return NewError("File transfer completed; Kindle catalog update has not been confirmed", 503)
		case <-time.After(150 * time.Millisecond):
		}
	}
}

// removeDirTreeAt recursively removes a real directory (never following symlinks)
// anchored at parentFD/name. Used to clean up orphaned `<book>.sdr` sidecar folders
// (including Scribe on-device PDF conversion caches) after book deletion.
func removeDirTreeAt(parentFD int, name string, depth int) error {
	if depth > 16 {
		return ErrPermissionDenied
	}
	var st unix.Stat_t
	if err := unix.Fstatat(parentFD, name, &st, unix.AT_SYMLINK_NOFOLLOW); err != nil {
		if errors.Is(err, unix.ENOENT) {
			return nil
		}
		return err
	}
	if st.Mode&unix.S_IFMT != unix.S_IFDIR {
		return nil
	}
	subFD, err := unix.Openat(parentFD, name, unix.O_RDONLY|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return err
	}
	sub := os.NewFile(uintptr(subFD), name)
	entries, readErr := sub.ReadDir(-1)
	if readErr == nil {
		for _, entry := range entries {
			var est unix.Stat_t
			if err := unix.Fstatat(subFD, entry.Name(), &est, unix.AT_SYMLINK_NOFOLLOW); err != nil {
				continue
			}
			if est.Mode&unix.S_IFMT == unix.S_IFDIR {
				_ = removeDirTreeAt(subFD, entry.Name(), depth+1)
			} else {
				_ = unix.Unlinkat(subFD, entry.Name(), 0)
			}
		}
	}
	_ = sub.Close()
	return unix.Unlinkat(parentFD, name, unix.AT_REMOVEDIR)
}

func sidecarName(bookName string) string {
	ext := path.Ext(bookName)
	if ext == "" {
		return ""
	}
	stem := strings.TrimSuffix(bookName, ext)
	if stem == "" {
		return ""
	}
	return stem + ".sdr"
}

func (backend) Mkdir(p string) error {
	rel, e := destination(p)
	if e != nil {
		return e
	}
	if shortcut(path.Clean("/" + p)) {
		return ErrPermissionDenied
	}
	dir, e := writeParent(rel, false)
	if e != nil {
		return e
	}
	defer dir.Close()
	return unix.Mkdirat(int(dir.Fd()), path.Base(rel), 0775)
}

func (backend) Rm(p string) error {
	rel, e := destination(p)
	if e != nil {
		return e
	}
	dir, e := writeParent(rel, false)
	if e != nil {
		return e
	}
	defer dir.Close()
	fd := int(dir.Fd())
	name := path.Base(rel)
	if book(rel) {
		bookChanges.Lock()
		defer bookChanges.Unlock()
	}
	var st unix.Stat_t
	if e = unix.Fstatat(fd, name, &st, unix.AT_SYMLINK_NOFOLLOW); e != nil {
		return e
	}
	switch st.Mode & unix.S_IFMT {
	case unix.S_IFDIR:
		e = unix.Unlinkat(fd, name, unix.AT_REMOVEDIR)
		if errors.Is(e, unix.ENOTEMPTY) {
			return NewError("Directory is not empty", 409)
		}
		return e
	case unix.S_IFREG:
		if st.Nlink != 1 || (book(rel) && !bookFormat(name)) {
			return ErrPermissionDenied
		}
	default:
		return ErrPermissionDenied
	}
	if e = unix.Unlinkat(fd, name, 0); e != nil {
		return e
	}
	if inside(rel, rec) {
		pruneEmptyRecordingDirs(path.Dir(rel))
		return nil
	}
	if book(rel) {
		native := "/mnt/us/documents/" + strings.TrimPrefix(rel, docs+"/")
		// The Kindle scanner receives the same unlink notification as an MTP deletion.
		catErr := awaitCatalog(native, false)
		if sdr := sidecarName(name); sdr != "" {
			_ = removeDirTreeAt(fd, sdr, 0)
		}
		return catErr
	}
	return nil
}

// pruneEmptyRecordingDirs removes empty page/notebook directories inside
// edata/documents/Recordings after a recording clip is deleted, stopping before Recordings itself.
func pruneEmptyRecordingDirs(dirRel string) {
	for cur := path.Clean(dirRel); cur != rec && strings.HasPrefix(cur, rec+"/"); cur = path.Dir(cur) {
		parent, err := writeParent(cur, false)
		if err != nil {
			return
		}
		err = unix.Unlinkat(int(parent.Fd()), path.Base(cur), unix.AT_REMOVEDIR)
		_ = parent.Close()
		if err != nil {
			return
		}
	}
}
