package trust

import (
	"errors"
	"os"
	"path/filepath"
	"syscall"
	"time"
	"unsafe"
)

// Go's mode bits do not restrict access on Windows. Create the trust directory
// with a protected, inheritable DACL for the current account alone. Files are
// always created inside this directory, including replacement files.
var advapi = syscall.NewLazyDLL("advapi32.dll")
var convertDescriptor = advapi.NewProc("ConvertStringSecurityDescriptorToSecurityDescriptorW")
var setSecurity = advapi.NewProc("SetFileSecurityW")

func private(info os.FileInfo) bool {
	st, ok := info.Sys().(*syscall.Win32FileAttributeData)
	return ok && st.FileAttributes&syscall.FILE_ATTRIBUTE_REPARSE_POINT == 0
}

func OwnedState(info os.FileInfo) bool { return info.IsDir() && private(info) }

func prepareDir(dir string) error {
	token, err := syscall.OpenCurrentProcessToken()
	if err != nil {
		return err
	}
	defer token.Close()
	user, err := token.GetTokenUser()
	if err != nil {
		return err
	}
	sid, err := user.User.Sid.String()
	if err != nil {
		return err
	}
	text, err := syscall.UTF16PtrFromString("D:P(A;OICI;FA;;;" + sid + ")")
	if err != nil {
		return err
	}
	path, err := syscall.UTF16PtrFromString(dir)
	if err != nil {
		return err
	}
	var descriptor uintptr
	ok, _, err := convertDescriptor.Call(uintptr(unsafe.Pointer(text)), 1, uintptr(unsafe.Pointer(&descriptor)), 0)
	if ok == 0 {
		return err
	}
	defer syscall.LocalFree(syscall.Handle(descriptor))
	var attr syscall.SecurityAttributes
	attr.Length = uint32(unsafe.Sizeof(attr))
	attr.SecurityDescriptor = descriptor
	if err = syscall.CreateDirectory(path, &attr); err != nil && !os.IsExist(err) {
		return err
	}
	info, err := os.Lstat(dir)
	if err != nil {
		return err
	}
	if !info.IsDir() || !private(info) {
		return errors.New("unsafe mesh trust directory")
	}
	const protectedDACL = 0x80000004
	ok, _, err = setSecurity.Call(uintptr(unsafe.Pointer(path)), protectedDACL, descriptor)
	if ok == 0 {
		return err
	}
	return nil
}

func syncDir(string) error { return nil }

func lock(dir string) (func(), error) {
	path, err := syscall.UTF16PtrFromString(filepath.Join(dir, "lock"))
	if err != nil {
		return nil, err
	}
	deadline := time.Now().Add(2 * time.Second)
	for {
		file, err := syscall.CreateFile(path, syscall.GENERIC_READ|syscall.GENERIC_WRITE, 0, nil, syscall.OPEN_ALWAYS, syscall.FILE_FLAG_OPEN_REPARSE_POINT, 0)
		if err == nil {
			return func() { syscall.CloseHandle(file) }, nil
		}
		if err != syscall.Errno(32) || time.Now().After(deadline) {
			return nil, err
		}
		time.Sleep(5 * time.Millisecond)
	}
}
