// A single private Linux VM per data folder. Requests and Docker clients go
// through user-only Unix sockets and a separate VZ socket per connection. The
// VM reaches the network through the NAT of macOS. It shares the
// home and temporary folders of the Mac user, for bind mounts only.
#import <Foundation/Foundation.h>
#import <Virtualization/Virtualization.h>
#import "Engine.h"
#import "Names.h"
#import "Ports.h"
#import "Relay.h"
#import "Settings.h"
#import "Share.h"
#include <arpa/inet.h>
#include <fcntl.h>
#include <poll.h>
#include <sys/resource.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/mount.h>
#include <unistd.h>

enum { readyPort = 4220, port = 4221, dockerPort = 4222, namePort = 4227, dialPort = 4223, changePort = 4224, clockPort = 4225, sshPort = 4226, limitPort = 4228, maxRequest = 131072, maxArchive = 512 * 1024 * 1024 };
static const off_t diskBytes = 4LL << 30; // The size of the template, and the least.
static const off_t largeDiskBytes = (off_t)newDiskGiB << 30; // The other template.
// Linux must never meet a full Mac disk: data it has accepted could not be
// stored. It stops accepting data while this much is still free.
static const int64_t spareBytes = 2LL << 30, leastStart = 512LL << 20;
static const double diskSeconds = 10;
static const rlim_t openFiles = 65536;
static const char *socketName = "control.sock";
static const char *sockets[] = {"control.sock", "docker.sock", "engine.sock"};
static const char *storeName = "images.ext4", *swapName = "swap.img";
static VZVirtualMachine *vm;
static VZVirtualMachineConfiguration *vmConfiguration;
static VZVirtioSocketDevice *device;
static VZVirtioSocketConnection *shutdownConnection;
static dispatch_source_t termination, parentWatch, listeners[3];
static BOOL stopping, ready, apiSocketAllowed;
static pid_t owner;
static int stateLock;
static CFAbsoluteTime launched, bootTime;
// Linux sleeps after a minute without clients, containers or open ports. Its
// memory goes to a file, so that only this small process remains.
static const char *memoryName = "memory.state";
static enum { awake, goingToSleep, asleep, waking } rest;
static int busy; // Relays and port claims, changed only on the main queue.
static CFAbsoluteTime lastUse;
static long lastWake;
static double idleSeconds = 60;
static const double wakeLimit = 5;
static NSMutableArray<void (^)(void)> *whenAwake;
static void wake(void);
static id delegate;
static void sendChanges(void);
static void awaitBoot(void);
static void startLinux(void);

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

static int64_t freeBytes(void) {
    struct statfs volume;
    return statfs(".", &volume) ? 0 : (int64_t)volume.f_bavail * volume.f_bsize;
}

static int64_t storedBytes(const char *name) {
    struct stat s;
    return lstat(name, &s) ? 0 : (int64_t)s.st_blocks * 512;
}

// What Linux may still write, after the part that swap can claim.
static int64_t roomBytes(void) {
    struct stat swap;
    int64_t unused = lstat(swapName, &swap) ? 0 : MAX(0, swap.st_size - (int64_t)swap.st_blocks * 512);
    return MAX(0, freeBytes() - spareBytes - unused);
}

// The most that the Linux disk may take of the Mac, with what it has already.
static int64_t diskLimit(void) { return storedBytes(storeName) + roomBytes(); }

static void provision(NSURL *resources) {
    stateLock = open("vm.lock", O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC, 0600);
    struct stat s;
    if (stateLock < 0 || fstat(stateLock, &s) || !S_ISREG(s.st_mode) || s.st_uid != geteuid()
        || s.st_nlink != 1 || flock(stateLock, LOCK_EX | LOCK_NB))
        fatal(@"The Linux store is busy. Quit the other copy of Bolt and try again.");
    off_t wanted = (off_t)engineSettings().diskGiB << 30;
    if (lstat(storeName, &s) == 0) {
        if (!S_ISREG(s.st_mode) || s.st_size < diskBytes || s.st_size % (1 << 30) || s.st_nlink != 1
            || s.st_uid != geteuid() || (s.st_mode & 077))
            fatal(@"The existing Linux disk is invalid or not private. It was left untouched.");
        // The file is sparse. Linux extends its filesystem once, before it serves.
        if (wanted > s.st_size && truncate(storeName, wanted)) fatal(@"Cannot enlarge the Linux disk.");
        return;
    }
    if (errno != ENOENT) fatal(@"Cannot open the existing Linux disk.");
    if (freeBytes() < spareBytes + leastStart)
        fatal(@"This Mac is low on storage. Linux needs 2.5 GiB of free space to start the first time.");
    // The filesystem of a new disk has its final size when it matches a template.
    // Otherwise Linux grows it once while it boots, before it serves anything.
    off_t seedBytes = wanted >= largeDiskBytes ? largeDiskBytes : diskBytes;
    NSString *seedName = seedBytes == largeDiskBytes ? @"store-64.seed" : @"store.seed";
    NSData *seed = [NSData dataWithContentsOfURL:[resources URLByAppendingPathComponent:seedName]];
    if (seed.length < 4108 || (seed.length - 8) % 4100 || memcmp(seed.bytes, "BOLTFS01", 8))
        fatal(@"The Linux disk template is missing or damaged. Reinstall Bolt.");
    char tmp[] = ".store-XXXXXX";
    int fd = mkstemp(tmp);
    BOOL ok = fd >= 0 && !ftruncate(fd, wanted);
    off_t last = -1;
    for (NSUInteger i = 8; ok && i < seed.length; i += 4100) {
        const uint8_t *record = (const uint8_t *)seed.bytes + i;
        uint32_t index;
        memcpy(&index, record, 4);
        off_t offset = (off_t)ntohl(index) * 4096;
        ok = offset > last && offset < seedBytes && pwrite(fd, record + 4, 4096, offset) == 4096;
        last = offset;
    }
    ok = ok && !fsync(fd) && !renamex_np(tmp, storeName, RENAME_EXCL);
    if (fd >= 0) { close(fd); if (!ok) unlink(tmp); }
    if (!ok) fatal(@"Cannot create the Linux disk. Check available storage and folder permissions.");
}

// Swap holds nothing of value between starts, so its sparse file starts empty.
static BOOL swapFile(NSInteger gib) {
    unlink(swapName);
    if (!gib) return NO;
    int fd = open(swapName, O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    BOOL ok = fd >= 0 && !ftruncate(fd, (off_t)gib << 30);
    if (fd >= 0) close(fd);
    if (!ok) fatal(@"Cannot create the swap file. Check available storage.");
    return YES;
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
    struct sockaddr_un addr = privateAddress(socketName);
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

static void cleanSockets(void) {
    for (size_t i = 0; i < sizeof sockets / sizeof *sockets; ++i) {
        if (!listeners[i]) continue;
        dispatch_source_cancel(listeners[i]);
        listeners[i] = nil;
        unlink(sockets[i]);
    }
}

static void accepting(size_t index, void (^handler)(int client)) {
    int fd = listenPrivately(sockets[index]);
    if (fd < 0) fatal([NSString stringWithFormat:@"Could not open %s in the Linux data folder.", sockets[index]]);
    listeners[index] = dispatch_source_create(DISPATCH_SOURCE_TYPE_READ, fd, 0, dispatch_get_main_queue());
    dispatch_source_set_cancel_handler(listeners[index], ^{ close(fd); });
    dispatch_source_set_event_handler(listeners[index], ^{
        for (int client; (client = accept(fd, NULL, NULL)) >= 0;) {
            fcntl(client, F_SETFD, FD_CLOEXEC);
            if (stopping || !sameUser(client)) close(client);
            else handler(client);
        }
    });
    dispatch_resume(listeners[index]);
}

static void release(void) {
    --busy;
    lastUse = CFAbsoluteTimeGetCurrent();
}

// Closing the user-side pipe (including on Cancel) closes its individual VZ
// connection. No command is replayed on failure.
static void forward(int client, uint32_t destination, NSData *prefix) {
    lastUse = CFAbsoluteTimeGetCurrent();
    if (rest != awake) {
        [whenAwake addObject:^{ forward(client, destination, prefix); }];
        wake();
        return;
    }
    ++busy;
    [device connectToPort:destination completionHandler:^(VZVirtioSocketConnection *conn, NSError *error) {
        if (error || !conn || stopping) { close(client); release(); return; }
        // A relay blocks its thread for the life of the connection. Dispatch
        // caps its pool at 64, which open event streams would use up.
        NSThread *thread = [[NSThread alloc] initWithBlock:^{
            if (!prefix || transfer(conn.fileDescriptor, (void *)prefix.bytes, prefix.length, YES))
                joinStreams(client, conn.fileDescriptor);
            close(client);
            dispatch_async(dispatch_get_main_queue(), ^{ [conn close]; release(); });
        }];
        thread.stackSize = 64 * 1024;
        thread.qualityOfService = NSQualityOfServiceUserInitiated;
        [thread start];
    }];
}

static off_t diskSize(void) {
    struct stat s;
    return lstat(storeName, &s) ? 0 : s.st_size;
}

static NSDictionary *status(void) {
    return @{@"state": stopping ? @"stopping" : !ready ? @"starting" : rest == awake ? @"running" : @"sleeping",
             @"wakeMilliseconds": @(lastWake), @"apiSocketAllowed": @(apiSocketAllowed),
             @"pid": @(getpid()), @"bootMilliseconds": @((long)((bootTime - launched) * 1000)),
             @"rosetta": @(rosettaReady()), @"cpus": @(vmConfiguration ? vmConfiguration.CPUCount : 0),
             @"memoryBytes": @(vmConfiguration ? vmConfiguration.memorySize : 0),
             @"diskBytes": @(diskSize()), @"diskStoredBytes": @(storedBytes(storeName)),
             @"storageRoomBytes": @(roomBytes())};
}

// One connection carries all file changes: a length, then paths that each end
// with a zero byte. A guest that falls behind loses events, not this process.
static VZVirtioSocketConnection *changes;
static int waitingChanges;
static void sendChanges(void) {
    [device connectToPort:changePort completionHandler:^(VZVirtioSocketConnection *conn, NSError *error) {
        if (!error) changes = conn;
    }];
}

static void startWatching(void) {
    dispatch_queue_t queue = dispatch_queue_create("changes", DISPATCH_QUEUE_SERIAL);
    watchShares(^(NSData *paths) {
        VZVirtioSocketConnection *conn = changes;
        // Nothing runs in a sleeping guest, so nothing there can be watching.
        if (stopping || rest != awake || !conn || waitingChanges > 64) return;
        ++waitingChanges;
        dispatch_async(queue, ^{
            uint32_t size = htonl((uint32_t)paths.length);
            (void)(transfer(conn.fileDescriptor, &size, sizeof size, YES)
                && transfer(conn.fileDescriptor, (void *)paths.bytes, paths.length, YES));
            dispatch_async(dispatch_get_main_queue(), ^{ --waitingChanges; });
        });
    });
}

// Linux keeps its own clock, which stands still while it or the Mac sleeps.
// Linux answers one byte once its clock is set. `done` runs on the main queue
// after that, or after the last of a few tries, so no client sees the old time.
static void setClockThen(int tries, void (^done)(void)) {
    [device connectToPort:clockPort completionHandler:^(VZVirtioSocketConnection *conn, NSError *error) {
        if (error || !conn) {
            // Right after a restore, Linux may not listen yet.
            if (tries > 1 && device)
                dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_MSEC), dispatch_get_main_queue(),
                               ^{ setClockThen(tries - 1, done); });
            else if (done) dispatch_async(dispatch_get_main_queue(), done);
            return;
        }
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            int fd = conn.fileDescriptor;
            struct timeval limit = {.tv_sec = 1};
            setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit);
            struct timespec now;
            clock_gettime(CLOCK_REALTIME, &now);
            uint64_t nanoseconds = CFSwapInt64HostToBig((uint64_t)now.tv_sec * NSEC_PER_SEC + (uint64_t)now.tv_nsec);
            char set;
            if (write(fd, &nanoseconds, sizeof nanoseconds) == sizeof nanoseconds) (void)!read(fd, &set, 1);
            dispatch_async(dispatch_get_main_queue(), ^{
                [conn close];
                if (done) done();
            });
        });
    }];
}

static void setClock(void) { setClockThen(1, nil); }

// Other programs fill and empty the Mac's disk too, so keep Linux up to date.
static void watchStorage(void) {
    static dispatch_source_t timer;
    static VZVirtioSocketDevice *informed; // A restored or new VM starts over.
    static int64_t sent;
    static BOOL low;
    timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue());
    dispatch_source_set_timer(timer, DISPATCH_TIME_NOW, 2 * NSEC_PER_SEC, NSEC_PER_SEC / 2);
    dispatch_source_set_event_handler(timer, ^{
        if (!ready || stopping || rest != awake) return;
        int64_t limit = diskLimit();
        BOOL nowLow = roomBytes() == 0;
        if (nowLow && !low)
            fprintf(stderr, "Bolt Linux: this Mac is low on storage. Containers cannot store more until you free some space.\n");
        low = nowLow;
        if (informed == device && llabs(limit - sent) < 128LL << 20) return;
        VZVirtioSocketDevice *current = device;
        [current connectToPort:limitPort completionHandler:^(VZVirtioSocketConnection *conn, NSError *error) {
            if (error || !conn) return;
            uint64_t bytes = CFSwapInt64HostToBig((uint64_t)limit);
            if (write(conn.fileDescriptor, &bytes, sizeof bytes) == sizeof bytes) { informed = current; sent = limit; }
            [conn close];
        }];
    });
    dispatch_resume(timer);
}

static void awakeAgain(void) {
    rest = awake;
    lastUse = CFAbsoluteTimeGetCurrent();
    NSArray *waiting = whenAwake;
    whenAwake = [NSMutableArray array];
    for (void (^action)(void) in waiting) action();
}

static void sleepNow(void) {
    if (@available(macOS 14.0, *)) {
        NSURL *file = [NSURL fileURLWithPath:@(memoryName)];
        rest = goingToSleep;
        [vm pauseWithCompletionHandler:^(NSError *error) {
            if (error) { awakeAgain(); return; }
            [vm saveMachineStateToURL:file completionHandler:^(NSError *saveError) {
                if (saveError) {
                    // For example a full disk. Continue, and try much later.
                    fprintf(stderr, "Bolt Linux: cannot sleep: %s\n", saveError.localizedDescription.UTF8String);
                    unlink(memoryName);
                    idleSeconds = 3600;
                    [vm resumeWithCompletionHandler:^(NSError *resumeError) {
                        if (resumeError) fatal(resumeError.localizedDescription);
                        awakeAgain();
                    }];
                    return;
                }
                // Releasing the paused VM returns its memory to the Mac.
                vm.delegate = nil;
                changes = nil;
                device = nil;
                vm = nil;
                rest = asleep;
                // Later, when the framework has let go of the VM as well.
                if (whenAwake.count || stopping) dispatch_async(dispatch_get_main_queue(), ^{ wake(); });
            }];
        }];
    }
}

// A macOS process of the former VM can hold the disk for a moment after it ended.
static BOOL diskInUse(NSError *error) {
    return [error.domain isEqual:VZErrorDomain] && error.code == VZErrorInvalidVirtualMachineConfiguration;
}

static void restore(CFAbsoluteTime start) {
    if (@available(macOS 14.0, *)) {
        vm = [[VZVirtualMachine alloc] initWithConfiguration:vmConfiguration];
        vm.delegate = (id<VZVirtualMachineDelegate>)delegate;
        device = (VZVirtioSocketDevice *)vm.socketDevices.firstObject;
        awaitBoot();
        [vm restoreMachineStateFromURL:[NSURL fileURLWithPath:@(memoryName)] completionHandler:^(NSError *error) {
            // Other errors stay. macOS does not load memory while the screen is locked.
            if (diskInUse(error) && CFAbsoluteTimeGetCurrent() - start < wakeLimit) {
                vm.delegate = nil;
                device = nil;
                vm = nil;
                dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_MSEC), dispatch_get_main_queue(),
                               ^{ restore(start); });
                return;
            }
            unlink(memoryName);
            if (error) {
                // Nothing ran when Linux fell asleep, and its files were on
                // disk by then. A fresh start serves the waiting clients too.
                fprintf(stderr, "Bolt Linux: could not continue from memory and starts again: %s\n",
                        error.localizedDescription.UTF8String);
                vm.delegate = nil;
                device = nil;
                vm = nil;
                launched = CFAbsoluteTimeGetCurrent();
                startLinux();
                return;
            }
            [vm resumeWithCompletionHandler:^(NSError *resumeError) {
                if (resumeError) fatal(resumeError.localizedDescription);
                sendChanges();
                setClockThen(100, ^{
                    lastWake = (long)((CFAbsoluteTimeGetCurrent() - start) * 1000);
                    awakeAgain();
                });
            }];
        }];
    }
}

static void wake(void) {
    if (rest != asleep) return;
    rest = waking;
    restore(CFAbsoluteTimeGetCurrent());
}

// The guest writes its files to disk and answers 0 if nothing runs in it.
static void sleepIfUnused(void) {
    if (rest != awake || !ready || stopping || busy || CFAbsoluteTimeGetCurrent() - lastUse < idleSeconds) return;
    ++busy;
    [device connectToPort:port completionHandler:^(VZVirtioSocketConnection *conn, NSError *error) {
        if (error || !conn) { release(); return; }
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
            uint32_t reply = 0;
            BOOL unused = header(conn.fileDescriptor, [NSData dataWithBytes:"@idle" length:6], 0)
                && transfer(conn.fileDescriptor, &reply, sizeof reply, NO) && ntohl(reply) == 0x80000000;
            dispatch_async(dispatch_get_main_queue(), ^{
                [conn close];
                BOOL alone = busy == 1;
                if (!unused) lastUse = CFAbsoluteTimeGetCurrent();
                --busy;
                if (unused && alone && !stopping) sleepNow();
            });
        });
    }];
}

static void watchIdleness(void) {
    unlink(memoryName); // Left over from a crash. The disk is newer.
    NSError *error = nil;
    if (@available(macOS 14.0, *)) {
        if (![vmConfiguration validateSaveRestoreSupportWithError:&error]) idleSeconds = INFINITY;
    } else {
        idleSeconds = INFINITY;
    }
    const char *chosen = getenv("BOLT_ENGINE_IDLE");
    if (chosen && idleSeconds < INFINITY) {
        idleSeconds = strtod(chosen, NULL);
        if (!(idleSeconds > 0)) idleSeconds = INFINITY;
    }
    static dispatch_source_t timer;
    timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue());
    double period = MIN(MAX(idleSeconds / 10, 0.5), 5);
    dispatch_source_set_timer(timer, DISPATCH_TIME_NOW, (uint64_t)(period * NSEC_PER_SEC), NSEC_PER_SEC / 2);
    __block double offset = 0;
    dispatch_source_set_event_handler(timer, ^{
        // The uptime clock stops while the Mac sleeps. A jump means a wake-up.
        double current = CFAbsoluteTimeGetCurrent() - clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1e9;
        if (offset && fabs(current - offset) > 1 && ready && rest == awake) setClock();
        offset = current;
        sleepIfUnused();
    });
    dispatch_resume(timer);
}

static void listenForClients(void) {
    if (stopping) return;
    bootTime = CFAbsoluteTimeGetCurrent();
    ready = YES;
    accepting(0, ^(int client) { forward(client, port, nil); });
    accepting(1, ^(int client) { forward(client, dockerPort, nil); });
    lastUse = bootTime;
    sendChanges();
    startWatching();
    watchIdleness();
    watchStorage();
    puts("READY");
    fflush(stdout);
}

// The guest connects once, as soon as its agent accepts requests. There is no
// retry loop, so a start costs only the time that Linux itself needs.
@interface ReadyListener : NSObject <VZVirtioSocketListenerDelegate>
@end
@implementation ReadyListener
- (BOOL)listener:(VZVirtioSocketListener *)socket
    shouldAcceptNewConnection:(VZVirtioSocketConnection *)connection
               fromSocketDevice:(VZVirtioSocketDevice *)source {
    (void)socket; (void)connection; (void)source;
    if (!ready && !stopping) listenForClients();
    else if (rest == waking) {
        lastWake = 0;
        bootTime = CFAbsoluteTimeGetCurrent();
        sendChanges();
        awakeAgain();
    }
    return YES; // Releasing the connection closes it.
}
@end
// The guest keeps one connection open per published port.
@interface PortListener : NSObject <VZVirtioSocketListenerDelegate>
@end
@implementation PortListener
- (BOOL)listener:(VZVirtioSocketListener *)socket
    shouldAcceptNewConnection:(VZVirtioSocketConnection *)connection
               fromSocketDevice:(VZVirtioSocketDevice *)source {
    (void)socket; (void)source;
    if (stopping) return NO;
    ++busy; // An open port keeps Linux awake.
    NSThread *thread = [[NSThread alloc] initWithBlock:^{
        servePortClaim(connection.fileDescriptor, ^(int client, NSData *greeting) {
            dispatch_async(dispatch_get_main_queue(), ^{ forward(client, dialPort, greeting); });
        });
        dispatch_async(dispatch_get_main_queue(), ^{ [connection close]; release(); });
    }];
    thread.stackSize = 64 * 1024;
    [thread start];
    return YES;
}
@end
static ReadyListener *readyDelegate;
static PortListener *portDelegate;

// Containers that mount the guest's SSH agent socket reach the agent of the Mac
// user here. Keys stay on the Mac. Only signatures cross over.
static int connectAgent(void) {
    const char *path = getenv("SSH_AUTH_SOCK");
    struct sockaddr_un address = {.sun_family = AF_UNIX};
    if (!path || !*path || strlcpy(address.sun_path, path, sizeof address.sun_path) >= sizeof address.sun_path)
        return -1;
    int agent = socket(AF_UNIX, SOCK_STREAM, 0);
    if (agent >= 0 && connect(agent, (struct sockaddr *)&address, sizeof address)) {
        close(agent);
        agent = -1;
    }
    return agent;
}

@interface AgentListener : NSObject <VZVirtioSocketListenerDelegate>
@end
@implementation AgentListener
- (BOOL)listener:(VZVirtioSocketListener *)socket
    shouldAcceptNewConnection:(VZVirtioSocketConnection *)connection
               fromSocketDevice:(VZVirtioSocketDevice *)source {
    (void)socket; (void)source;
    int agent = stopping ? -1 : connectAgent();
    if (agent < 0) return NO;
    ++busy;
    NSThread *thread = [[NSThread alloc] initWithBlock:^{
        joinStreams(agent, connection.fileDescriptor);
        close(agent);
        dispatch_async(dispatch_get_main_queue(), ^{ [connection close]; release(); });
    }];
    thread.stackSize = 64 * 1024;
    [thread start];
    return YES;
}
@end
static AgentListener *agentDelegate;

@interface NameListener : NSObject <VZVirtioSocketListenerDelegate>
@end
@implementation NameListener
- (BOOL)listener:(VZVirtioSocketListener *)socket
    shouldAcceptNewConnection:(VZVirtioSocketConnection *)connection
               fromSocketDevice:(VZVirtioSocketDevice *)source {
    (void)socket; (void)source;
    NSThread *thread = [[NSThread alloc] initWithBlock:^{
        answerNameQuery(connection.fileDescriptor);
        [connection close];
    }];
    thread.stackSize = 256 * 1024;
    [thread start];
    return YES;
}
@end
static NameListener *nameDelegate;

static void awaitBoot(void) {
    VZVirtioSocketListener *socket = [VZVirtioSocketListener new];
    readyDelegate = [ReadyListener new];
    socket.delegate = readyDelegate;
    [device setSocketListener:socket forPort:readyPort];
    VZVirtioSocketListener *names = [VZVirtioSocketListener new];
    nameDelegate = [NameListener new];
    names.delegate = nameDelegate;
    [device setSocketListener:names forPort:namePort];
    VZVirtioSocketListener *ports = [VZVirtioSocketListener new];
    portDelegate = [PortListener new];
    ports.delegate = portDelegate;
    [device setSocketListener:ports forPort:dialPort];
    VZVirtioSocketListener *agents = [VZVirtioSocketListener new];
    agentDelegate = [AgentListener new];
    agents.delegate = agentDelegate;
    [device setSocketListener:agents forPort:sshPort];
}

static void stop(void) {
    if (stopping) return;
    if (rest == goingToSleep || rest == asleep || rest == waking) {
        // Wake Linux for a clean shutdown of its filesystem.
        cleanSockets();
        [whenAwake addObject:^{ stop(); }];
        wake();
        return;
    }
    stopping = YES;
    cleanSockets();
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

static VZVirtioBlockDeviceConfiguration *drive(NSURL *url, BOOL readOnly) {
    NSError *error = nil;
    VZDiskImageStorageDeviceAttachment *attachment =
        [[VZDiskImageStorageDeviceAttachment alloc] initWithURL:url readOnly:readOnly
            cachingMode:VZDiskImageCachingModeAutomatic synchronizationMode:VZDiskImageSynchronizationModeFull
            error:&error];
    if (!attachment) fatal(error.localizedDescription);
    return [[VZVirtioBlockDeviceConfiguration alloc] initWithAttachment:attachment];
}

static void startLinux(void) {
    vm = [[VZVirtualMachine alloc] initWithConfiguration:vmConfiguration];
    vm.delegate = (id<VZVirtualMachineDelegate>)delegate;
    device = (VZVirtioSocketDevice *)vm.socketDevices.firstObject;
    awaitBoot();
    [vm startWithCompletionHandler:^(NSError *error) {
        if (!error) return;
        // The configuration was valid before.
        if (!diskInUse(error) || stopping || CFAbsoluteTimeGetCurrent() - launched > diskSeconds) fatal(error.localizedDescription);
        vm.delegate = nil;
        device = nil;
        vm = nil;
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 10 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{ startLinux(); });
    }];
}

// "bolt engine start" may already run the VM of this folder. The desktop app
// then uses it and leaves it running. No data is touched here.
static void attach(void) {
    if (!serving(askEngine("status"))) return;
    puts("READY");
    fflush(stdout);
    while (getppid() == owner && askEngine("status")) sleep(1);
    exit(getppid() == owner ? 125 : 0);
}

// A stable address keeps the DHCP lease of this VM across restarts.
static VZMACAddress *networkAddress(void) {
    static NSString *const name = @"network-address";
    NSString *saved = [NSString stringWithContentsOfFile:name encoding:NSASCIIStringEncoding error:nil];
    VZMACAddress *address = saved ? [[VZMACAddress alloc] initWithString:saved] : nil;
    if (address.isLocallyAdministeredAddress && address.isUnicastAddress) return address;
    address = VZMACAddress.randomLocallyAdministeredAddress;
    [address.string writeToFile:name atomically:YES encoding:NSASCIIStringEncoding error:nil];
    return address;
}

// A Unix socket cannot be used over VirtioFS. Tell the guest the exact Mac
// names for its own endpoint. Hex keeps spaces and shell characters out of
// kernel arguments. Include both /tmp and /private/tmp spellings if needed.
static NSString *apiSocketArguments(const char *folder) {
    if (!apiSocketAllowed) return @"";
    char real[PATH_MAX];
    if (!getcwd(real, sizeof real)) fatal(@"Cannot locate the engine folder.");
    NSMutableString *arguments = [NSMutableString string];
    for (NSString *directory in [NSOrderedSet orderedSetWithArray:@[@(folder), @(real)]]) {
        NSString *path = [directory stringByAppendingPathComponent:@"docker.sock"];
        const unsigned char *bytes = (const unsigned char *)path.UTF8String;
        if (strlen((const char *)bytes) >= sizeof(((struct sockaddr_un *)0)->sun_path))
            fatal(@"The engine folder path is too long to share its API socket.");
        [arguments appendString:@" bolt.api_socket="];
        for (; *bytes; ++bytes) [arguments appendFormat:@"%02x", *bytes];
    }
    return arguments;
}

int managedMain(int argc, char **argv) {
    if (argc >= 2 && !strcmp(argv[1], "engine")) return engineCommand(argc, argv);
    if (argc < 3) fatal(@"Expected a private Linux data folder.");
    signal(SIGPIPE, SIG_IGN);
    // Every client needs two files. Programs from the Finder may open only 256.
    struct rlimit files;
    if (!getrlimit(RLIMIT_NOFILE, &files) && files.rlim_cur < openFiles) {
        files.rlim_cur = MIN(files.rlim_max, openFiles);
        (void)setrlimit(RLIMIT_NOFILE, &files);
    }
    NSURL *resources = [[[[NSURL fileURLWithPath:@(argv[0])] URLByDeletingLastPathComponent]
                         URLByDeletingLastPathComponent] URLByAppendingPathComponent:@"Resources"];
    privateDirectory(argv[2]);
    whenAwake = [NSMutableArray array];
    if (strcmp(argv[1], "managed")) return request(argc, argv);
    // A detached engine keeps running without the desktop app.
    apiSocketAllowed = argc == 5 && !strcmp(argv[3], "--detached") && !strcmp(argv[4], "--allow-api-socket");
    argc -= apiSocketAllowed;
    BOOL detached = !strcmp(argv[argc - 1], "--detached");
    argc -= detached;
    if ((argc != 3 && argc != 5) || !VZVirtualMachine.isSupported) fatal(@"Virtualization is unavailable on this Mac.");
    launched = CFAbsoluteTimeGetCurrent();
    owner = detached ? 0 : getppid();
    if (!detached) attach();
    provision(resources);
    VZLinuxBootLoader *loader = [[VZLinuxBootLoader alloc]
        initWithKernelURL:[resources URLByAppendingPathComponent:@"vmlinuz"]];
    loader.initialRamdiskURL = [resources URLByAppendingPathComponent:@"initramfs"];
    BOOL debug = getenv("BOLT_GUEST_DEBUG") != NULL;
    // Without a console the kernel skips printing thousands of boot messages.
    loader.commandLine = [debug ? @"console=hvc0 panic=1 rdinit=/init fb_tunnels=initns bolt.managed"
                               : @"panic=1 quiet loglevel=0 rdinit=/init fb_tunnels=initns bolt.managed"
                                stringByAppendingFormat:@" bolt.disk_limit=%lld%@%@", diskLimit(), shareArguments(), apiSocketArguments(argv[2])];
    VZVirtualMachineConfiguration *config = vmConfiguration = [VZVirtualMachineConfiguration new];
    config.bootLoader = loader;
    EngineSettings sizes = engineSettings();
    NSInteger cpus = argc == 5 ? [@(argv[3]) integerValue] : sizes.cpus ?: 2;
    NSInteger gib = argc == 5 ? [@(argv[4]) integerValue] : sizes.memoryGiB ?: 1;
    if (cpus < 1 || cpus > 16 || gib < 1 || gib > 32 ||
        (NSUInteger)cpus > VZVirtualMachineConfiguration.maximumAllowedCPUCount ||
        ((uint64_t)gib << 30) > VZVirtualMachineConfiguration.maximumAllowedMemorySize)
        fatal(@"Choose fewer CPUs or less memory in Settings.");
    config.CPUCount = cpus;
    config.memorySize = (uint64_t)gib << 30;
    config.storageDevices = @[drive([resources URLByAppendingPathComponent:@"guest.img"], YES),
                              drive([NSURL fileURLWithPath:@(storeName)], NO)];
    if (swapFile(sizes.swapGiB))
        config.storageDevices = [config.storageDevices arrayByAddingObject:drive([NSURL fileURLWithPath:@(swapName)], NO)];
    config.entropyDevices = @[[[VZVirtioEntropyDeviceConfiguration alloc] init]];
    VZVirtioNetworkDeviceConfiguration *network = [[VZVirtioNetworkDeviceConfiguration alloc] init];
    network.attachment = [[VZNATNetworkDeviceAttachment alloc] init];
    network.MACAddress = networkAddress();
    config.networkDevices = @[network];
    config.directorySharingDevices = shareDevices();
    config.socketDevices = @[[[VZVirtioSocketDeviceConfiguration alloc] init]];
    if (debug) {
        VZVirtioConsoleDeviceSerialPortConfiguration *serial = [[VZVirtioConsoleDeviceSerialPortConfiguration alloc] init];
        serial.attachment = [[VZFileHandleSerialPortAttachment alloc]
            initWithFileHandleForReading:nil fileHandleForWriting:NSFileHandle.fileHandleWithStandardError];
        config.serialPorts = @[serial];
    }
    NSError *error = nil;
    if (![config validateWithError:&error]) fatal(error.localizedDescription);
    delegate = [ManagedVM new];
    signal(SIGTERM, SIG_IGN);
    termination = dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, SIGTERM, 0, dispatch_get_main_queue());
    dispatch_source_set_event_handler(termination, ^{ stop(); });
    dispatch_resume(termination);
    atexit(cleanSockets);
    // Engine commands are answered here, without involving the guest.
    accepting(2, ^(int client) {
        dispatch_async(dispatch_get_main_queue(), ^{
            if (answerEngineCommand(client, status())) stop();
        });
    });
    if (!detached) {
        parentWatch = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, dispatch_get_main_queue());
        dispatch_source_set_timer(parentWatch, DISPATCH_TIME_NOW, NSEC_PER_SEC, 100 * NSEC_PER_MSEC);
        dispatch_source_set_event_handler(parentWatch, ^{ if (owner <= 1 || getppid() != owner) stop(); });
        dispatch_resume(parentWatch);
    }
    startLinux();
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 30LL * NSEC_PER_SEC),
                   dispatch_get_main_queue(), ^{ if (!ready && !stopping) fatal(@"Linux did not start within 30 seconds."); });
    dispatch_main();
}
