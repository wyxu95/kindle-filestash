package kindle

import (
	"bytes"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/hex"
	"encoding/json"
	. "github.com/mickael-kerjean/filestash/server/common"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path"
	"regexp"
	"strings"
	"time"
)

const app = "/mnt/userstore/extensions/notebook-filestash"
const recordings = "/mnt/base-us/documents/Recordings"

type Book struct {
	ID, Name string
}
type backend struct{}

func init() { Backend.Register("kindle", &backend{}) }
func (b backend) Init(p map[string]string, _ *App) (IBackend, error) {
	raw, e := os.ReadFile(app + "/login.sha256")
	sum := sha256.Sum256([]byte(p["password"]))
	if e != nil || subtle.ConstantTimeCompare([]byte(strings.TrimSpace(string(raw))), []byte(hex.EncodeToString(sum[:]))) != 1 {
		return nil, ErrAuthenticationFailed
	}
	return b, nil
}
func (backend) LoginForm() Form {
	return Form{Elmnts: []FormElement{{Name: "type", Type: "hidden", Value: "kindle"}, {Name: "password", Type: "password", Placeholder: "Password"}}}
}
func (backend) Home() (string, error) { return "/", nil }
func (backend) Meta(string) Metadata {
	return Metadata{CanCreateFile: NewBool(false), CanCreateDirectory: NewBool(false), CanRename: NewBool(false), CanMove: NewBool(false), CanUpload: NewBool(false), CanDelete: NewBool(false)}
}
func (backend) Mkdir(string) error           { return ErrPermissionDenied }
func (backend) Rm(string) error              { return ErrPermissionDenied }
func (backend) Mv(string, string) error      { return ErrPermissionDenied }
func (backend) Save(string, io.Reader) error { return ErrPermissionDenied }
func (backend) Touch(string) error           { return ErrPermissionDenied }

type entry struct {
	name, root, rel string
	size            int64
	modified        time.Time
}

func (e entry) Name() string       { return e.name }
func (e entry) Size() int64        { return e.size }
func (e entry) ModTime() time.Time { return e.modified }
func (e entry) Sys() any           { return nil }
func (e entry) IsDir() bool        { return e.root == "" }
func (e entry) Mode() fs.FileMode {
	if e.IsDir() {
		return fs.ModeDir | 0555
	}
	return 0444
}

var idOK = regexp.MustCompile("^[A-Za-z0-9_!-]+$")

func catalog() (map[string]entry, error) {
	raw, e := exec.Command("/usr/bin/sqlite3", "-readonly", "-json", "/var/local/ksdk.asset.db", "SELECT ASSET_ID AS ID, coalesce(nullif(json_extract(ADDITIONAL_DATA,'$.title'),''),nullif(TITLE,''),ASSET_ID) AS Name FROM Nodes WHERE TYPE='NOTEBOOK' ORDER BY ASSET_ID").Output()
	if e != nil {
		return nil, e
	}
	var books []Book
	if e = json.Unmarshal(raw, &books); e != nil {
		return nil, e
	}
	m := map[string]entry{"/": {name: "/"}, "/笔记本": {name: "笔记本"}, "/录音": {name: "录音"}}
	add := func(virtual, root, rel string, info fs.FileInfo) {
		m[virtual] = entry{path.Base(virtual), root, rel, info.Size(), info.ModTime()}
		for parent := path.Dir(virtual); parent != "/"; parent = path.Dir(parent) {
			m[parent] = entry{name: path.Base(parent)}
		}
	}
	for _, b := range books {
		if !idOK.MatchString(b.ID) || b.Name == "" || path.Base(b.Name) != b.Name {
			continue
		}
		notebooks := "/mnt/base-us/.notebooks"
		rel := b.ID + "/nbk"
		if !fs.ValidPath(b.Name) || strings.Contains(b.Name, "/") {
			continue
		}
		if _, collision := m["/笔记本/"+b.Name+".nbk"]; collision {
			b.Name += " (" + b.ID + ")"
		}
		if info, e := os.Lstat(notebooks + "/" + rel); e == nil && info.Mode().IsRegular() {
			add("/笔记本/"+b.Name+".nbk", notebooks, rel, info)
		}
		dir := recordings + "/" + b.ID
		folders, _ := os.ReadDir(dir)
		publish := func(pg, sub string, files []os.DirEntry) {
			for _, f := range files {
				if !strings.HasPrefix(f.Name(), ".") && strings.EqualFold(path.Ext(f.Name()), ".wav") && f.Type().IsRegular() {
					info, e := f.Info()
					if e == nil {
						add(path.Join("/录音", b.Name, pg, f.Name()), recordings, path.Join(b.ID, sub, f.Name()), info)
					}
				}
			}
		}
		publish("未关联页", "", folders)
		for _, p := range folders {
			if p.IsDir() && idOK.MatchString(p.Name()) {
				n := p.Name()
				files, _ := os.ReadDir(dir + "/" + p.Name())
				publish(n, p.Name(), files)
			}
		}
	}
	return m, nil
}
func (backend) Ls(p string) ([]os.FileInfo, error) {
	p = path.Clean("/" + p)
	if !shortcut(p) {
		rel := rawRel(p)
		dir, err := openPhysical(rel)
		if err != nil {
			return nil, err
		}
		defer dir.Close()
		files, err := dir.Readdir(-1)
		if err != nil {
			return nil, err
		}
		out := []os.FileInfo{}
		if rel == "." {
			out = append(out, entry{name: "电子书"}, entry{name: "笔记本"}, entry{name: "录音"})
		}
		for _, v := range files {
			if !physicalAllowed(path.Join(rel, v.Name())) || v.Mode()&os.ModeSymlink != 0 || (!v.IsDir() && !v.Mode().IsRegular()) {
				continue
			}
			if rel == "." && (v.Name() == "电子书" || shortcut("/"+v.Name())) {
				continue
			}
			out = append(out, v)
		}
		return out, nil
	}
	m, e := catalog()
	if e != nil {
		return nil, e
	}
	p = path.Clean(p)
	dir, ok := m[p]
	if !ok || !dir.IsDir() {
		return nil, ErrNotFound
	}
	out := []os.FileInfo{}
	for k, v := range m {
		if k != "/" && path.Dir(k) == p {
			out = append(out, v)
		}
	}
	return out, nil
}
func (backend) Stat(p string) (os.FileInfo, error) {
	p = path.Clean("/" + p)
	if !shortcut(p) {
		f, e := openPhysical(rawRel(p))
		if e != nil {
			return nil, e
		}
		defer f.Close()
		return f.Stat()
	}
	m, e := catalog()
	if e != nil {
		return nil, e
	}
	v, ok := m[path.Clean(p)]
	if !ok {
		return nil, ErrNotFound
	}
	return v, nil
}
func (b backend) Cat(p string) (io.ReadCloser, error) {
	p = path.Clean("/" + p)
	rel := rawRel(p)
	if shortcut(p) {
		v, e := b.Stat(p)
		if e != nil {
			return nil, e
		}
		f := v.(entry)
		if f.IsDir() {
			return nil, ErrNotFound
		}
		switch f.root {
		case recordings:
			rel = path.Join("edata/documents/Recordings", f.rel)
		case "/mnt/base-us/.notebooks":
			rel = path.Join("edata/.notebooks", f.rel)
		default:
			return nil, ErrNotFound
		}
	}
	r, e := openPhysical(rel)
	if e != nil {
		return nil, e
	}
	info, e := r.Stat()
	if e != nil || !info.Mode().IsRegular() {
		r.Close()
		return nil, ErrNotFound
	}
	if strings.HasPrefix(rel, "edata/.notebooks/") && path.Base(rel) == "nbk" {
		defer r.Close()
		stable := func() bool {
			ji, err := os.Lstat(path.Join(userstore, rel+"-journal"))
			if err != nil && !os.IsNotExist(err) {
				return false
			}
			if err == nil && ji.Size() > 0 {
				return false
			}
			cur, err := os.Lstat(path.Join(userstore, rel))
			return err == nil && os.SameFile(info, cur) && cur.ModTime() == info.ModTime() && cur.Size() == info.Size()
		}
		if info.Size() > 128<<20 || !stable() {
			return nil, ErrConflict
		}
		data, err := io.ReadAll(io.LimitReader(r, info.Size()+1))
		if err != nil {
			return nil, err
		}
		if int64(len(data)) != info.Size() || !stable() {
			return nil, ErrConflict
		}
		return io.NopCloser(bytes.NewReader(data)), nil
	}
	return r, nil
}
