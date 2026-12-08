//go:build linux

package kindle

import (
	"io/fs"
	"os"
	"path"
	"strings"
	"syscall"

	. "github.com/mickael-kerjean/filestash/server/common"
)

const userstore = "/mnt/userstore"

func physicalAllowed(rel string) bool {
	if rel == "." {
		return true
	}
	if !fs.ValidPath(rel) {
		return false
	}
	lower := strings.ToLower(rel)
	for _, dir := range []string{"lost+found", "edata/system", "edata/.hidden", "edata/.active_content_sandbox", "edata/.kss", "edata/.sync", "koreader/settings", "koreader/cache", "koreader/clipboard", "koreader/history.lua", "koreader/defaults.custom.lua", "koreader/settings.reader.lua", "extensions/notebook-filestash/data"} {
		if lower == dir || strings.HasPrefix(lower, dir+"/") {
			return false
		}
	}
	for _, c := range strings.Split(lower, "/") {
		if strings.HasPrefix(c, ".") && c != ".notebooks" {
			return false
		}
		if strings.Contains(c, "password") || strings.Contains(c, "credential") || strings.Contains(c, "cookie") || strings.Contains(c, "token") || strings.Contains(c, "secret") || strings.Contains(c, "host_key") || strings.Contains(c, "authorized_keys") {
			return false
		}
		switch c {
		case "ssh", "login.sha256", "users", "id_rsa", "id_dsa", "id_ed25519", "id_ecdsa", "nbk-journal", "dropbear.out":
			return false
		}
	}
	switch path.Ext(lower) {
	case ".log", ".bak", ".pem", ".key", ".p12", ".pfx", ".sqlite", ".sqlite3", ".db":
		return false
	}
	return true
}

// Kindle exposes notebook files through its shared mount even when newly
// created backing directories are searchable only by root.
func readLocation(rel string) (string, string) {
	if rel == "edata/.notebooks" || strings.HasPrefix(rel, "edata/.notebooks/") {
		return "/mnt/us", strings.TrimPrefix(rel, "edata/")
	}
	return userstore, rel
}

// Check each component on the same descriptor used for access. A symlink in
// an otherwise visible directory must not lead into a private subtree.
func openPhysical(rel string) (*os.File, error) {
	if !physicalAllowed(rel) {
		return nil, ErrPermissionDenied
	}
	return openUnder(readLocation(rel))
}

func openUnder(base, rel string) (*os.File, error) {
	fd, err := syscall.Open(base, syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	if rel != "." {
		parts := strings.Split(rel, "/")
		for i, c := range parts {
			flags := syscall.O_RDONLY | syscall.O_NOFOLLOW | syscall.O_CLOEXEC | syscall.O_NONBLOCK
			if i < len(parts)-1 {
				flags |= syscall.O_DIRECTORY
			}
			next, e := syscall.Openat(fd, c, flags, 0)
			syscall.Close(fd)
			if e != nil {
				return nil, e
			}
			fd = next
		}
	}
	f := os.NewFile(uintptr(fd), rel)
	info, e := f.Stat()
	if e != nil || (!info.IsDir() && (!info.Mode().IsRegular() || info.Sys().(*syscall.Stat_t).Nlink > 1)) {
		f.Close()
		return nil, ErrNotFound
	}
	return f, nil
}
func rawRel(p string) string {
	p = strings.TrimPrefix(path.Clean("/"+p), "/")
	if p == "电子书" || strings.HasPrefix(p, "电子书/") {
		return "edata/documents" + strings.TrimPrefix(p, "电子书")
	}
	if p == "" {
		return "."
	}
	return p
}
func shortcut(p string) bool {
	return p == "/笔记本" || strings.HasPrefix(p, "/笔记本/") || p == "/录音" || strings.HasPrefix(p, "/录音/")
}
