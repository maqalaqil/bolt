// One short-lived Apple Silicon VM per job. Only a read-only root and a fresh
// request/reply disk are attached. The guest has no network or host shares.
#import <Foundation/Foundation.h>
#import <Virtualization/Virtualization.h>
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>

static VZVirtualMachine *machine;
static int requestFD = -1;
static NSString *requestPath;
static void cleanup(void) {
    if (requestPath) unlink(requestPath.fileSystemRepresentation);
    if (requestFD >= 0) close(requestFD);
}

static void fail(NSString *message) __attribute__((noreturn));
static void fail(NSString *message) {
    fprintf(stderr, "Bolt guest: %s\n", message.UTF8String);
    exit(125);
}

// The first 32 KiB belong to the request and progress header. The guest
// publishes only synced prefixes and always sends a final size at shutdown.
// Serialize progress and final output off the VM queue. A reader that stops
// draining its pipe must not delay cancellation or the VM watchdog.
static dispatch_queue_t outputQueue;
enum { outputOffset = 64 * 512, outputLimit = 262145 };
static unsigned emitted;
static unsigned char output[outputLimit];

static void emitThrough(unsigned length) {
    if (length <= emitted) return;
    if (length > outputLimit) fail(@"Invalid guest log size.");
    size_t count = length - emitted;
    if (pread(requestFD, output + emitted, count, outputOffset + emitted) != (ssize_t)count)
        fail(@"Could not read the job output.");
    while (emitted < length) {
        ssize_t n = write(STDOUT_FILENO, output + emitted, length - emitted);
        if (n == -1 && errno == EINTR) continue;
        if (n <= 0) fail(@"Could not deliver the job output.");
        emitted += (unsigned)n;
    }
}

static void streamProgress(void) {
    char header[513] = {0};
    unsigned length;
    if (pread(requestFD, header, 512, 0) == 512 &&
        sscanf(header, "BOLT-LOG %u", &length) == 1 && length <= outputLimit)
        emitThrough(length);
}

@interface Guest : NSObject <VZVirtualMachineDelegate>
@end
@implementation Guest
- (void)guestDidStopVirtualMachine:(VZVirtualMachine *)vm {
    dispatch_async(outputQueue, ^{
        char header[513] = {0};
        unsigned code = 0, length = 0;
        if (pread(requestFD, header, 512, 0) != 512 ||
            sscanf(header, "BOLT-EXIT %u %u", &code, &length) != 2 ||
            code > 255 || length > outputLimit || length < emitted) {
            fail(@"Linux stopped before reporting an exit status. Check the installed kernel.");
        }
        emitThrough(length);
        exit((int)code);
    });
}
- (void)virtualMachine:(VZVirtualMachine *)vm didStopWithError:(NSError *)error {
    fail(error.localizedDescription);
}
@end

static Guest *delegate;
static dispatch_source_t termination, progress;
static VZVirtioBlockDeviceConfiguration *disk(NSURL *url, BOOL readOnly) {
    NSError *error = nil;
    VZDiskImageStorageDeviceAttachment *attachment =
        [[VZDiskImageStorageDeviceAttachment alloc] initWithURL:url readOnly:readOnly error:&error];
    if (!attachment) fail(error.localizedDescription);
    return [[VZVirtioBlockDeviceConfiguration alloc] initWithAttachment:attachment];
}

extern int managedMain(int argc, char **argv);

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc >= 2 && strcmp(argv[1], "run-stdin") && strcmp(argv[1], "run"))
            return managedMain(argc, argv);
        BOOL useInput = argc == 3 && !strcmp(argv[1], "run-stdin");
        if ((!useInput && (argc != 4 || strcmp(argv[1], "run"))) ||
            (strcmp(argv[2], "ro") && strcmp(argv[2], "rw"))) {
            fail(@"Expected run-stdin ro|rw, or run ro|rw SCRIPT.");
        }
        char buffer[16385];
        const char *program = useInput ? buffer : argv[3];
        size_t length = useInput ? fread(buffer, 1, sizeof buffer, stdin) : strlen(program);
        if ((useInput && ferror(stdin)) || !length || length > 16384 || memchr(program, 0, length))
            fail(@"Expected a script of 1 to 16384 bytes without NUL characters.");
        if (![VZVirtualMachine isSupported]) fail(@"Virtualization is unavailable on this Mac.");
        NSURL *contents = [[[NSURL fileURLWithPath:@(argv[0])] URLByDeletingLastPathComponent]
                            URLByDeletingLastPathComponent];
        NSFileManager *files = NSFileManager.defaultManager;
        NSString *override = NSProcessInfo.processInfo.environment[@"BOLT_KERNEL"];
        if (!override.length) override = nil;
        NSURL *kernel = [contents URLByAppendingPathComponent:@"Resources/vmlinuz"];
        BOOL bundled = override == nil && [files isReadableFileAtPath:kernel.path];
        if (!bundled) {
            NSString *path = override ?: @"/Applications/Docker.app/Contents/Resources/linuxkit/kernel";
            BOOL directory = NO;
            if (![path hasPrefix:@"/"] || ![files fileExistsAtPath:path isDirectory:&directory]
                || directory || ![files isReadableFileAtPath:path])
                fail(@"No readable ARM64 kernel. Use a complete Bolt build or set BOLT_KERNEL.");
            kernel = [NSURL fileURLWithPath:path];
        }
        NSURL *image = [contents URLByAppendingPathComponent:@"Resources/guest.img"];
        // Never interpolate the script into a shell command on the host.
        char *path = strdup([NSTemporaryDirectory() stringByAppendingPathComponent:@"bolt-job.XXXXXX"].fileSystemRepresentation);
        if (!path) fail(@"Could not allocate a request path.");
        requestFD = mkstemp(path);
        if (requestFD == -1) fail(@"Could not create a private job file.");
        requestPath = @(path);
        free(path);
        atexit(cleanup);
        signal(SIGTERM, SIG_IGN);
        termination = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGTERM, 0, dispatch_get_main_queue());
        dispatch_source_set_event_handler(termination, ^{ exit(143); });
        dispatch_resume(termination);
        if (ftruncate(requestFD, 512 * 1024) || dprintf(requestFD, "%s %zu\n", argv[2], length) < 0 ||
            pwrite(requestFD, program, length, 512) != (ssize_t)length) {
            fail(@"Could not write the guest request.");
        }
        VZVirtualMachineConfiguration *config = [VZVirtualMachineConfiguration new];
        VZLinuxBootLoader *loader = [[VZLinuxBootLoader alloc] initWithKernelURL:kernel];
        if (bundled) {
            loader.initialRamdiskURL = [contents URLByAppendingPathComponent:@"Resources/initramfs"];
            if (![files isReadableFileAtPath:loader.initialRamdiskURL.path])
                fail(@"The bundled Linux boot files are incomplete. Rebuild or reinstall Bolt.");
            loader.commandLine = @"console=hvc0 panic=1 quiet rdinit=/bolt-boot";
        } else {
            loader.commandLine = @"console=hvc0 panic=1 quiet root=/dev/vda ro rootfstype=ext4 init=/init";
        }
        // No job in this disposable VM uses a fallback tunnel. Keep those
        // interfaces in the VM's initial namespace, outside each offline job.
        loader.commandLine = [loader.commandLine stringByAppendingString:@" fb_tunnels=initns"];
        config.bootLoader = loader;
        config.CPUCount = 2;
        config.memorySize = 512UL * 1024 * 1024;
        config.storageDevices = @[disk(image, YES), disk([NSURL fileURLWithPath:requestPath], NO)];
        config.entropyDevices = @[[[VZVirtioEntropyDeviceConfiguration alloc] init]];
        VZVirtioConsoleDeviceSerialPortConfiguration *port =
            [[VZVirtioConsoleDeviceSerialPortConfiguration alloc] init];
        port.attachment = [[VZFileHandleSerialPortAttachment alloc]
            initWithFileHandleForReading:nil fileHandleForWriting:[NSFileHandle fileHandleForWritingAtPath:@"/dev/null"]];
        config.serialPorts = @[port];
        NSError *error = nil;
        if (![config validateWithError:&error]) fail(error.localizedDescription);
        machine = [[VZVirtualMachine alloc] initWithConfiguration:config];
        delegate = [Guest new];
        machine.delegate = delegate;
        outputQueue = dispatch_queue_create("bolt.guest.logs", DISPATCH_QUEUE_SERIAL);
        progress = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, outputQueue);
        dispatch_source_set_timer(progress, dispatch_time(DISPATCH_TIME_NOW, 100 * NSEC_PER_MSEC),
                                  100 * NSEC_PER_MSEC, 10 * NSEC_PER_MSEC);
        dispatch_source_set_event_handler(progress, ^{ streamProgress(); });
        dispatch_resume(progress);
        [machine startWithCompletionHandler:^(NSError *startError) {
            if (startError) fail(startError.localizedDescription);
            // The host and VM now hold descriptors. Remove the directory entry
            // promptly so an interrupted job does not leave its script behind.
            if (!unlink(requestPath.fileSystemRepresentation)) requestPath = nil;
        }];
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 70LL * NSEC_PER_SEC),
                       dispatch_get_main_queue(), ^{
            fail(@"The guest timed out. Check kernel compatibility and job duration.");
        });
    }
    dispatch_main();
}
