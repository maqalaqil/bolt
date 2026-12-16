//go:build darwin || linux

package cache

import (
	"os"
	"syscall"
	"time"
)

func openPrivate(path string, mode int) (*os.File, error) {
	f, e := os.OpenFile(path, mode|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0600)
	if e != nil {
		return nil, e
	}
	fi, e := f.Stat()
	if e != nil || !fi.Mode().IsRegular() || fi.Mode().Perm()&0077 != 0 {
		f.Close()
		return nil, errUnsafe
	}
	st, ok := fi.Sys().(*syscall.Stat_t)
	if !ok || st.Uid != uint32(os.Geteuid()) || st.Nlink != 1 {
		f.Close()
		return nil, errUnsafe
	}
	return f, nil
}
func readFile(path string) (*os.File, error) { return openPrivate(path, os.O_RDONLY) }
func writerLock(path string) (func(), error) {
	f, e := openPrivate(path, os.O_RDWR|os.O_CREATE)
	if e != nil {
		return nil, e
	}
	deadline := time.Now().Add(5 * time.Second)
	for {
		e = syscall.Flock(int(f.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
		if e == nil {
			return func() { _ = f.Close() }, nil
		}
		if e != syscall.EWOULDBLOCK || time.Now().After(deadline) {
			f.Close()
			return nil, e
		}
		time.Sleep(10 * time.Millisecond)
	}
}
func syncDirectory(path string) error {
	f, e := os.Open(path)
	if e != nil {
		return e
	}
	defer f.Close()
	return f.Sync()
}
