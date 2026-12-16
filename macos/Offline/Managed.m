// A single private Linux VM per live Bolt application. Requests go through a
// user-only Unix socket and a separate VZ socket for each command. The VM
// has no network device, shared folders, clipboard, or host API listener.
#import <Foundation/Foundation.h>
#import <Virtualization/Virtualization.h>
#include <arpa/inet.h>
#include <fcntl.h>
#include <poll.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

enum { port = 4221, maxRequest = 131072, maxArchive = 512 * 1024 * 1024 };
static const off_t diskBytes = 4LL << 30;
static const char *socketName = "control.sock";
static const char *storeName = "images.ext4";
static VZVirtualMachine *vm;
static VZVirtioSocketDevice *device;
static VZVirtioSocketConnection *shutdownConnection;
static dispatch_source_t termination, parentWatch, listener;
static BOOL stopping, ready;
static pid_t owner;
static int stateLock, server = -1;

static void fatal(NSString *message) __attribute__((noreturn));
static void fatal(NSString *message) {
    fprintf(stderr, "Bolt Linux: %s\n", message.UTF8String);
    exit(125);
}

static void privateDirectory(const char *path) {
    umask(077);
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    struct stat s;
    if (fd < 0 || fstat(fd, &s) || s.st_uid != geteuid() || (s.st_mode & 0777) != 0700 || fchdir(fd))
        fatal(@"Choose a private data folder owned by the current user.");
    close(fd);
}

static void provision(NSURL *resources) {
    stateLock = open("vm.lock", O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC, 0600);
    struct stat s;
    if (stateLock < 0 || fstat(stateLock, &s) || !S_ISREG(s.st_mode) || s.st_uid != geteuid()
        || s.st_nlink != 1 || flock(stateLock, LOCK_EX | LOCK_NB))
        fatal(@"The Linux store is busy. Quit the other copy of Bolt and try again.");
    if (lstat(storeName, &s) == 0) {
        if (!S_ISREG(s.st_mode) || s.st_size != diskBytes || s.st_nlink != 1
            || s.st_uid != geteuid() || (s.st_mode & 077))
            fatal(@"The existing Linux disk is invalid or not private. It was left untouched.");
        return;
    }
    if (errno != ENOENT) fatal(@"Cannot open the existing Linux disk.");
    NSData *seed = [NSData dataWithContentsOfURL:[resources URLByAppendingPathComponent:@"store.seed"]];
    if (seed.length < 4108 || (seed.length - 8) % 4100 || memcmp(seed.bytes, "BOLTFS01", 8))
        fatal(@"The Linux disk template is missing or damaged. Reinstall Bolt.");
    char tmp[] = ".store-XXXXXX";
    int fd = mkstemp(tmp);
    BOOL ok = fd >= 0 && !ftruncate(fd, diskBytes);
    off_t last = -1;
    for (NSUInteger i = 8; ok && i < seed.length; i += 4100) {
        const uint8_t *record = (const uint8_t *)seed.bytes + i;
        uint32_t index;
        memcpy(&index, record, 4);
        off_t offset = (off_t)ntohl(index) * 4096;
        ok = offset > last && offset < diskBytes && pwrite(fd, record + 4, 4096, offset) == 4096;
        last = offset;
    }
    ok = ok && !fsync(fd) && !renamex_np(tmp, storeName, RENAME_EXCL);
    if (fd >= 0) { close(fd); if (!ok) unlink(tmp); }
    if (!ok) fatal(@"Cannot create the Linux disk. Check available storage and folder permissions.");
}

static BOOL transfer(int fd, void *buffer, size_t size, BOOL send) {
    uint8_t *p = buffer;
    while (size) {
        ssize_t n = send ? write(fd, p, size) : read(fd, p, size);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0 && errno == EAGAIN) {
            struct pollfd item = {fd, send ? POLLOUT : POLLIN, 0};
            if (poll(&item, 1, 30000) > 0) continue;
        }
        if (n <= 0) return NO;
        size -= n;
        p += n;
    }
    return YES;
}

static BOOL header(int fd, NSData *payload, uint32_t count) {
    uint32_t lengths[] = {htonl((uint32_t)payload.length), htonl(count)};
    return transfer(fd, lengths, sizeof lengths, YES) && transfer(fd, (void *)payload.bytes, payload.length, YES);
}

static struct sockaddr_un endpoint(void) {
    struct sockaddr_un addr = {.sun_family = AF_UNIX, .sun_len = sizeof addr};
    strlcpy(addr.sun_path, socketName, sizeof addr.sun_path);
    return addr;
}

static BOOL sameUser(int fd) {
    uid_t user;
    gid_t group;
    return !getpeereid(fd, &user, &group) && user == geteuid();
}

static int request(int argc, char **argv) {
    NSArray *args = nil;
    uint32_t archive = 0;
    if (argc == 3 && !strcmp(argv[1], "request-stdin")) {
        uint8_t buffer[maxRequest + 1];
        size_t len = fread(buffer, 1, sizeof buffer, stdin);
        if (ferror(stdin) || !len || len > maxRequest) fatal(@"Invalid command length.");
        args = [NSJSONSerialization JSONObjectWithData:[NSData dataWithBytes:buffer length:len]
                                               options:0 error:nil];
    } else if (argc >= 5 && !strcmp(argv[1], "request") && !strcmp(argv[3], "--")) {
        args = [NSProcessInfo.processInfo.arguments subarrayWithRange:NSMakeRange(4, argc - 4)];
    } else if (argc == 4 && !strcmp(argv[1], "import")) {
        struct stat s;
        if (fstat(STDIN_FILENO, &s) || !S_ISREG(s.st_mode) || s.st_size <= 0 || s.st_size > maxArchive
            || lseek(STDIN_FILENO, 0, SEEK_SET) != 0)
            fatal(@"Choose a nonempty regular archive up to 512 MiB.");
        archive = (uint32_t)s.st_size;
        args = @[@"import", @(argv[3])];
    }
    if (![args isKindOfClass:NSArray.class] || !args.count || args.count > 128)
        fatal(@"Expected a Bolt command.");
    NSMutableData *payload = [NSMutableData data];
    for (NSString *arg in args) {
        if (![arg isKindOfClass:NSString.class]) fatal(@"Invalid command argument.");
        NSData *data = [arg dataUsingEncoding:NSUTF8StringEncoding];
        if (!data.length || memchr(data.bytes, 0, data.length) || payload.length + data.length + 1 > maxRequest)
            fatal(@"Invalid command argument.");
        [payload appendData:data];
        [payload appendBytes:"" length:1];
    }
    if ([args.firstObject hasPrefix:@"@"]) fatal(@"Invalid command.");
    struct sockaddr_un addr = endpoint();
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0 || connect(fd, (struct sockaddr *)&addr, sizeof addr) || !sameUser(fd))
        fatal(@"The managed engine is unavailable. Start Bolt Linux and try again.");
    alarm(archive ? 240 : 75);
    if (!header(fd, payload, archive)) fatal(@"Connection closed before the command was sent.");
    uint8_t buf[65536];
    while (archive) {
        uint32_t take = MIN(archive, sizeof buf);
        if (!transfer(STDIN_FILENO, buf, take, NO) || !transfer(fd, buf, take, YES))
            fatal(@"Archive transfer interrupted.");
        archive -= take;
    }
    size_t remaining = 262145;
    for (;;) {
        uint32_t size;
        if (!transfer(fd, &size, sizeof size, NO)) fatal(@"The connection to Bolt Linux was interrupted.");
        size = ntohl(size);
        if ((size & 0xffffff00) == 0x80000000) return size & 255;
        if (!size || size > sizeof buf || size > remaining || !transfer(fd, buf, size, NO)
            || !transfer(STDOUT_FILENO, buf, size, YES)) fatal(@"Incomplete command output.");
        remaining -= size;
    }
}

// Relay in both directions. Closing the user-side pipe (including on Cancel)
// closes its individual VZ connection. No command is replayed on failure.
static void relay(int client, VZVirtioSocketConnection *connection) {
    struct pollfd fds[] = {{client, POLLIN, 0}, {connection.fileDescriptor, POLLIN, 0}};
    uint8_t buf[65536];
    while (poll(fds, 2, 190000) > 0) {
        for (int i = 0; i < 2; ++i) {
            if (!fds[i].revents) continue;
            ssize_t n = read(fds[i].fd, buf, sizeof buf);
            if (n < 0 && (errno == EINTR || errno == EAGAIN)) continue;
            if (n <= 0 || !transfer(fds[1 - i].fd, buf, n, YES)) return;
        }
    }
}

static void cleanSocket(void) {
    if (server >= 0) { unlink(socketName); close(server); server = -1; }
}

static void listenForClients(void) {
    if (stopping) return;
    struct sockaddr_un addr = endpoint();
    struct stat s;
    if (!lstat(socketName, &s) && (!S_ISSOCK(s.st_mode) || s.st_uid != geteuid() || unlink(socketName)))
        fatal(@"An existing file occupies the Bolt socket path.");
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0 || bind(fd, (struct sockaddr *)&addr, sizeof addr) || listen(fd, 16)
        || fcntl(fd, F_SETFL, O_NONBLOCK)) fatal(@"Could not start the private Bolt connection.");
    server = fd;
    atexit(cleanSocket);
    listener = dispatch_source_create(DISPATCH_SOURCE_TYPE_READ, fd, 0, dispatch_get_main_queue());
    dispatch_source_set_event_handler(listener, ^{
        int client = accept(fd, NULL, NULL);
        if (client < 0) return;
        if (stopping || !sameUser(client) || fcntl(client, F_SETFL, O_NONBLOCK)) { close(client); return; }
        [device connectToPort:port completionHandler:^(VZVirtioSocketConnection *conn, NSError *error) {
            if (error || !conn || stopping) { close(client); return; }
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
                relay(client, conn);
                [conn close];
                close(client);
            });
        }];
    });
    dispatch_resume(listener);
    ready = YES;
    puts("READY");
    fflush(stdout);
}

static void checkBoot(void) {
    if (stopping) return;
    [device connectToPort:port completionHandler:^(VZVirtioSocketConnection *conn, NSError *error) {
        if (stopping) return;
        if (error || !conn) {
            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 100 * NSEC_PER_MSEC),
                           dispatch_get_main_queue(), ^{ checkBoot(); });
            return;
        }
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            uint32_t code;
            NSData *ping = [NSData dataWithBytes:"@ping" length:6];
            BOOL success = header(conn.fileDescriptor, ping, 0)
                && transfer(conn.fileDescriptor, &code, 4, NO) && ntohl(code) == 0x80000000;
            [conn close];
            dispatch_async(dispatch_get_main_queue(), ^{
                if (stopping) return;
                if (!success) fatal(@"The Linux engine did not answer its startup check.");
                listenForClients();
            });
        });
    }];
}

static void stop(void) {
    if (stopping) return;
    stopping = YES;
    if (listener) dispatch_source_cancel(listener);
    if (server >= 0) unlink(socketName);
    if (device) {
        [device connectToPort:port completionHandler:^(VZVirtioSocketConnection *conn, NSError *error) {
            if (conn && !error) {
                shutdownConnection = conn;
                header(conn.fileDescriptor, [NSData dataWithBytes:"@shutdown" length:10], 0);
            }
        }];
    }
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 4LL * NSEC_PER_SEC),
                   dispatch_get_main_queue(), ^{ exit(0); });
}

@interface ManagedVM : NSObject <VZVirtualMachineDelegate>
@end
@implementation ManagedVM
- (void)guestDidStopVirtualMachine:(VZVirtualMachine *)machine {
    if (!stopping) fatal(@"Linux stopped unexpectedly. Check available disk space and restart Bolt.");
    exit(0);
}
- (void)virtualMachine:(VZVirtualMachine *)machine didStopWithError:(NSError *)error {
    fatal(error.localizedDescription);
}
@end

static ManagedVM *delegate;
static VZVirtioBlockDeviceConfiguration *drive(NSURL *url, BOOL readOnly) {
    NSError *error = nil;
    VZDiskImageStorageDeviceAttachment *attachment =
        [[VZDiskImageStorageDeviceAttachment alloc] initWithURL:url readOnly:readOnly
            cachingMode:VZDiskImageCachingModeAutomatic synchronizationMode:VZDiskImageSynchronizationModeFull
            error:&error];
    if (!attachment) fatal(error.localizedDescription);
    return [[VZVirtioBlockDeviceConfiguration alloc] initWithAttachment:attachment];
}

int managedMain(int argc, char **argv) {
    if (argc < 3) fatal(@"Expected a private Linux data folder.");
    signal(SIGPIPE, SIG_IGN);
    NSURL *resources = [[[[NSURL fileURLWithPath:@(argv[0])] URLByDeletingLastPathComponent]
                         URLByDeletingLastPathComponent] URLByAppendingPathComponent:@"Resources"];
    privateDirectory(argv[2]);
    if (strcmp(argv[1], "managed")) return request(argc, argv);
    if ((argc != 3 && argc != 5) || !VZVirtualMachine.isSupported) fatal(@"Virtualization is unavailable on this Mac.");
    owner = getppid();
    provision(resources);
    VZLinuxBootLoader *loader = [[VZLinuxBootLoader alloc]
        initWithKernelURL:[resources URLByAppendingPathComponent:@"vmlinuz"]];
    loader.initialRamdiskURL = [resources URLByAppendingPathComponent:@"initramfs"];
    loader.commandLine = @"console=hvc0 panic=1 quiet rdinit=/bolt-boot fb_tunnels=initns bolt.managed";
    VZVirtualMachineConfiguration *config = [VZVirtualMachineConfiguration new];
    config.bootLoader = loader;
    NSInteger cpus = argc == 5 ? [@(argv[3]) integerValue] : 2;
    NSInteger gib = argc == 5 ? [@(argv[4]) integerValue] : 1;
    if (cpus < 1 || cpus > 16 || gib < 1 || gib > 32 ||
        (NSUInteger)cpus > VZVirtualMachineConfiguration.maximumAllowedCPUCount ||
        ((uint64_t)gib << 30) > VZVirtualMachineConfiguration.maximumAllowedMemorySize)
        fatal(@"Choose fewer CPUs or less memory in Settings.");
    config.CPUCount = cpus;
    config.memorySize = (uint64_t)gib << 30;
    config.storageDevices = @[drive([resources URLByAppendingPathComponent:@"guest.img"], YES),
                              drive([NSURL fileURLWithPath:@(storeName)], NO)];
    config.entropyDevices = @[[[VZVirtioEntropyDeviceConfiguration alloc] init]];
    config.socketDevices = @[[[VZVirtioSocketDeviceConfiguration alloc] init]];
    VZVirtioConsoleDeviceSerialPortConfiguration *serial = [[VZVirtioConsoleDeviceSerialPortConfiguration alloc] init];
    NSFileHandle *log = getenv("BOLT_GUEST_DEBUG") ? NSFileHandle.fileHandleWithStandardError
                                                    : [NSFileHandle fileHandleForWritingAtPath:@"/dev/null"];
    serial.attachment = [[VZFileHandleSerialPortAttachment alloc] initWithFileHandleForReading:nil
                                                                         fileHandleForWriting:log];
    config.serialPorts = @[serial];
    NSError *error = nil;
    if (![config validateWithError:&error]) fatal(error.localizedDescription);
    vm = [[VZVirtualMachine alloc] initWithConfiguration:config];
    delegate = [ManagedVM new];
    vm.delegate = delegate;
    signal(SIGTERM, SIG_IGN);
    termination = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGTERM, 0, dispatch_get_main_queue());
    dispatch_source_set_event_handler(termination, ^{ stop(); });
    dispatch_resume(termination);
    parentWatch = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue());
    dispatch_source_set_timer(parentWatch, DISPATCH_TIME_NOW, NSEC_PER_SEC, 100 * NSEC_PER_MSEC);
    dispatch_source_set_event_handler(parentWatch, ^{ if (owner <= 1 || getppid() != owner) stop(); });
    dispatch_resume(parentWatch);
    [vm startWithCompletionHandler:^(NSError *startError) {
        if (startError) fatal(startError.localizedDescription);
        device = (VZVirtioSocketDevice *)vm.socketDevices.firstObject;
        checkBoot();
    }];
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 30LL * NSEC_PER_SEC),
                   dispatch_get_main_queue(), ^{ if (!ready && !stopping) fatal(@"Linux did not start within 30 seconds."); });
    dispatch_main();
}
