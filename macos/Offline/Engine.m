#import "Engine.h"
#import "Relay.h"
#import "Settings.h"
#include <errno.h>
#include <fcntl.h>
#include <mach-o/dyld.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <string.h>
#include <sys/file.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <unistd.h>

extern char **environ;
static const char *engineSocket = "engine.sock";
enum { startSeconds = 35, stopSeconds = 8, commandLimit = 16 };

static int fail(NSString *message) {
    fprintf(stderr, "Bolt engine: %s\n", message.UTF8String);
    return 1;
}

static BOOL enterFolder(const char *path, BOOL create) {
    umask(077);
    if (create) mkdir(path, 0700);
    int fd = open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    struct stat s;
    BOOL ok = fd >= 0 && !fstat(fd, &s) && s.st_uid == geteuid() && (s.st_mode & 0777) == 0700 && !fchdir(fd);
    if (fd >= 0) close(fd);
    return ok;
}

NSDictionary *askEngine(const char *command) {
    struct sockaddr_un addr = privateAddress(engineSocket);
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return nil;
    struct timeval limit = {.tv_sec = 5};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &limit, sizeof limit);
    NSMutableData *reply = [NSMutableData data];
    if (!connect(fd, (struct sockaddr *)&addr, sizeof addr) && sameUser(fd)
        && write(fd, command, strlen(command)) == (ssize_t)strlen(command)) {
        shutdown(fd, SHUT_WR);
        uint8_t buffer[4096];
        for (ssize_t n; reply.length < 65536 && (n = read(fd, buffer, sizeof buffer)) > 0;)
            [reply appendBytes:buffer length:(NSUInteger)n];
    }
    close(fd);
    id value = reply.length ? [NSJSONSerialization JSONObjectWithData:reply options:0 error:nil] : nil;
    return [value isKindOfClass:NSDictionary.class] ? value : nil;
}

BOOL serving(NSDictionary *status) {
    // A sleeping engine accepts clients as well. They wake it.
    return [@[@"running", @"sleeping"] containsObject:status[@"state"] ?: @""];
}

BOOL answerEngineCommand(int client, NSDictionary *status) {
    // Commands are a few bytes from the same user. Never wait for a slow one.
    char command[commandLimit + 1] = {0};
    struct pollfd item = {client, POLLIN, 0};
    ssize_t size = poll(&item, 1, 200) > 0 ? read(client, command, commandLimit) : 0;
    BOOL stop = size == 4 && !strcmp(command, "stop");
    if (stop || (size == 6 && !strcmp(command, "status"))) {
        NSData *reply = [NSJSONSerialization dataWithJSONObject:status options:0 error:nil];
        // The reply fits in any socket buffer, so this cannot block.
        if (write(client, reply.bytes, reply.length) < 0) stop = NO;
    }
    close(client);
    return stop;
}

static NSString *dockerEndpoint(void) {
    char folder[PATH_MAX];
    return getcwd(folder, sizeof folder) ? [NSString stringWithFormat:@"unix://%s/docker.sock", folder] : @"";
}

// The control socket is gone during shutdown and may also be temporarily
// unreachable. Only report "stopped" (or launch a replacement) if the VM
// no longer holds the store. The new VM still takes its own exclusive lock.
static BOOL storeAvailable(void) {
    int fd = open("vm.lock", O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC);
    if (fd < 0) return errno == ENOENT;
    struct stat s;
    BOOL available = !fstat(fd, &s) && S_ISREG(s.st_mode) && s.st_uid == geteuid()
        && s.st_nlink == 1 && !flock(fd, LOCK_SH | LOCK_NB);
    close(fd);
    return available;
}

static int unavailable(void) {
    return fail(@"The engine did not answer and the Linux store is busy or unavailable. Check engine.log and retry.");
}

static int show(NSDictionary *status, BOOL json) {
    NSMutableDictionary *result = [NSMutableDictionary dictionaryWithDictionary:status ?: @{@"state": @"stopped"}];
    result[@"dockerHost"] = dockerEndpoint();
    result[@"settings"] = describeSettings();
    if (json) {
        NSData *data = [NSJSONSerialization dataWithJSONObject:result options:NSJSONWritingSortedKeys
                        | NSJSONWritingWithoutEscapingSlashes error:nil];
        printf("%.*s\n", (int)data.length, (const char *)data.bytes);
    } else {
        printf("%s\n", [result[@"state"] UTF8String]);
        if (status) printf("DOCKER_HOST=%s\n", [result[@"dockerHost"] UTF8String]);
    }
    return 0;
}

// A disk from before large disks were the default stays as it is, because older
// versions of Bolt could not open it any more.
static void offerLargerDisk(void) {
    NSInteger size = [describeSettings()[@"diskGiB"] integerValue];
    if (size < newDiskGiB)
        printf("The Linux disk is limited to %ld GiB. To allow %d GiB and keep all data, run:\n"
               "  bolt engine set --disk %d && bolt engine restart\n", (long)size, newDiskGiB, newDiskGiB);
}

static int start(const char *folder, BOOL grant) {
    NSDictionary *current = askEngine("status");
    if (serving(current)) {
        if (grant && ![current[@"apiSocketAllowed"] boolValue])
            return fail(@"The running engine does not permit socket mounts. When safe to stop all containers, run bolt engine restart --allow-api-socket.");
        return 0;
    }
    if (!current && !storeAvailable()) return unavailable();
    char program[PATH_MAX];
    uint32_t size = sizeof program;
    if (_NSGetExecutablePath(program, &size)) return fail(@"Cannot find this program.");
    int output[2];
    if (pipe(output)) return fail(@"Cannot start the engine.");
    fcntl(output[0], F_SETFD, FD_CLOEXEC);
    posix_spawn_file_actions_t files;
    posix_spawnattr_t attributes;
    posix_spawn_file_actions_init(&files);
    posix_spawnattr_init(&attributes);
    // A new session keeps the engine alive when this terminal closes. Errors
    // go to a log, because nobody reads them after the start.
    posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETSID | POSIX_SPAWN_CLOEXEC_DEFAULT);
    posix_spawn_file_actions_addopen(&files, 0, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_adddup2(&files, output[1], 1);
    posix_spawn_file_actions_addopen(&files, 2, "engine.log", O_WRONLY | O_CREAT | O_TRUNC, 0600);
    char *arguments[] = {program, "managed", (char *)folder, "--detached", grant ? "--allow-api-socket" : NULL, NULL};
    pid_t pid;
    int error = posix_spawn(&pid, program, &files, &attributes, arguments, environ);
    posix_spawn_file_actions_destroy(&files);
    posix_spawnattr_destroy(&attributes);
    close(output[1]);
    if (error) return fail(@(strerror(error)));
    char line[8] = {0};
    size_t length = 0;
    struct pollfd item = {output[0], POLLIN, 0};
    while (length < 6 && poll(&item, 1, startSeconds * 1000) > 0) {
        ssize_t n = read(output[0], line + length, 6 - length);
        if (n <= 0) break;
        length += (size_t)n;
    }
    close(output[0]);
    if (!strcmp(line, "READY\n")) { offerLargerDisk(); return 0; }
    NSString *reason = [NSString stringWithContentsOfFile:@"engine.log" encoding:NSUTF8StringEncoding error:nil];
    reason = [reason stringByTrimmingCharactersInSet:NSCharacterSet.whitespaceAndNewlineCharacterSet];
    return fail(reason.length ? reason : @"Linux did not start.");
}

static int stopEngine(void) {
    // A missing reply can mean a lost command, not just an idle store. In
    // particular, start() would happily reuse a VM that never received stop.
    BOOL acknowledged = askEngine("stop") != nil;
    int lock = open("vm.lock", O_RDWR | O_NOFOLLOW | O_CLOEXEC);
    if (lock < 0) {
        if (errno == ENOENT && !acknowledged && !askEngine("status")) return 0;
        return fail(@"Cannot verify that the Linux engine released its store.");
    }
    // The VM holds this lock until exit, including while its sockets are
    // disappearing. Retry a lost stop once, never kill a PID from a reply.
    for (int i = 0; i < stopSeconds * 200; ++i) {
        if (!flock(lock, LOCK_EX | LOCK_NB)) { close(lock); return 0; }
        if (errno != EWOULDBLOCK && errno != EINTR) {
            close(lock);
            return fail(@"Cannot check the Linux engine lock.");
        }
        if (i == 20 && !acknowledged) acknowledged = askEngine("stop") != nil;
        usleep(5000);
    }
    close(lock);
    if (!acknowledged) return fail(@"The engine still owns the store and did not confirm shutdown. Check bolt engine status --json.");
    return fail(@"The engine is still stopping. Check again in a moment.");
}

int engineCommand(int argc, char **argv) {
    signal(SIGPIPE, SIG_IGN);
    BOOL json = argc == 5 && !strcmp(argv[3], "--json");
    const char *command = argc >= 4 ? argv[2] : "", *folder = argc >= 4 ? argv[argc - 1] : "";
    BOOL isStatus = !strcmp(command, "status"), isSet = !strcmp(command, "set");
    if (isSet) {
        if (folder[0] != '/' || !enterFolder(folder, YES))
            return fail(@"Choose a private data folder owned by the current user.");
        NSString *problem = saveEngineSettings(argc - 4, argv + 3);
        if (problem) return fail(problem);
        puts(askEngine("status") ? "Saved. Run \"bolt engine restart\" to apply the change. This stops all containers."
                                 : "Saved for the next start.");
        return 0;
    }
    BOOL starting = !strcmp(command, "start") || !strcmp(command, "restart");
    BOOL grant = starting && argc == 5 && !strcmp(argv[3], "--allow-api-socket");
    if ((argc != 4 && !(json && isStatus) && !grant) || folder[0] != '/')
        return fail(@"Expected start or restart [--allow-api-socket], stop, set or status [--json], then the data folder.");
    if (!enterFolder(folder, starting)) {
        if (isStatus && access(folder, F_OK)) return show(nil, json);
        return fail(@"Choose a private data folder owned by the current user.");
    }
    if (isStatus) {
        NSDictionary *status = askEngine("status");
        if (!status && !storeAvailable()) return unavailable();
        return show(status, json);
    }
    if (grant) fprintf(stderr, "Bolt: a container mounting the API socket has full control of the engine, even with :ro.\n");
    if (!strcmp(command, "start")) return start(folder, grant);
    if (!strcmp(command, "stop")) return stopEngine();
    if (!strcmp(command, "restart")) return stopEngine() ?: start(folder, grant);
    return fail(@"Expected start, stop, restart or status.");
}
