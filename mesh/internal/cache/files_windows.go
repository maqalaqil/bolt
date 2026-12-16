package cache

import (
	"os"
	"syscall"
	"time"
)

func openPrivate(path string, access, sharing, creation uint32) (*os.File, error) {
	p, e := syscall.UTF16PtrFromString(path)
	if e != nil {
		return nil, e
	}
	h, e := syscall.CreateFile(p, access, sharing, nil, creation, syscall.FILE_FLAG_OPEN_REPARSE_POINT, 0)
	if e != nil {
		return nil, e
	}
	var info syscall.ByHandleFileInformation
	if syscall.GetFileInformationByHandle(h, &info) != nil || info.FileAttributes&(syscall.FILE_ATTRIBUTE_DIRECTORY|syscall.FILE_ATTRIBUTE_REPARSE_POINT) != 0 || info.NumberOfLinks != 1 {
		syscall.CloseHandle(h)
		return nil, errUnsafe
	}
	return os.NewFile(uintptr(h), path), nil
}
func readFile(path string) (*os.File, error) {
	return openPrivate(path, syscall.GENERIC_READ, syscall.FILE_SHARE_READ|syscall.FILE_SHARE_DELETE, syscall.OPEN_EXISTING)
}
func writerLock(path string) (func(), error) {
	deadline := time.Now().Add(5 * time.Second)
	for {
		f, e := openPrivate(path, syscall.GENERIC_READ|syscall.GENERIC_WRITE, 0, syscall.OPEN_ALWAYS)
		if e == nil {
			return func() { _ = f.Close() }, nil
		}
		if e != syscall.Errno(32) || time.Now().After(deadline) {
			return nil, e
		}
		time.Sleep(10 * time.Millisecond)
	}
}
func syncDirectory(string) error { return nil }
