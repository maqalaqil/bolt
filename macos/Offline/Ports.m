#import "Ports.h"
#import "Relay.h"
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>

static void answer(int fd, NSString *text) {
    NSData *data = [[text stringByAppendingString:@"\n"] dataUsingEncoding:NSUTF8StringEncoding];
    // A short line always fits into an empty socket buffer.
    (void)!write(fd, data.bytes, data.length);
}

static BOOL readLine(int fd, char *line, size_t size) {
    for (size_t used = 0; used + 1 < size;) {
        struct pollfd item = {fd, POLLIN, 0};
        if (poll(&item, 1, 5000) <= 0) return NO;
        ssize_t n = read(fd, line + used, 1);
        if (n <= 0) return NO;
        if (line[used] == '\n') { line[used] = 0; return YES; }
        ++used;
    }
    return NO;
}

// macOS lets ordinary users open ports below 1024 only on every address. Such
// a listener then drops the clients that did not use the requested address.
static int listenOn(struct in_addr address, uint16_t port, BOOL *filter) {
    int fd = socket(AF_INET, SOCK_STREAM, 0), on = 1;
    if (fd < 0) return -1;
    struct sockaddr_in target = {.sin_len = sizeof target, .sin_family = AF_INET,
                                 .sin_port = htons(port), .sin_addr = address};
    *filter = NO;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof on);
    int result = bind(fd, (struct sockaddr *)&target, sizeof target);
    if (result && errno == EACCES && address.s_addr != INADDR_ANY) {
        target.sin_addr.s_addr = INADDR_ANY;
        *filter = YES;
        result = bind(fd, (struct sockaddr *)&target, sizeof target);
    }
    if (result || listen(fd, 256) || fcntl(fd, F_SETFD, FD_CLOEXEC) || fcntl(fd, F_SETFL, O_NONBLOCK)) {
        int error = errno;
        close(fd);
        errno = error;
        return -1;
    }
    return fd;
}

void servePortClaim(int claim, void (^connect)(int client, uint16_t port)) {
    char line[64], host[INET_ADDRSTRLEN], extra;
    unsigned number;
    struct in_addr address;
    if (!readLine(claim, line, sizeof line) || sscanf(line, "tcp %15[0-9.] %5u%c", host, &number, &extra) != 2
        || !number || number > 65535 || inet_pton(AF_INET, host, &address) != 1) {
        answer(claim, @"unsupported port request");
        return;
    }
    BOOL filter;
    int fd = listenOn(address, (uint16_t)number, &filter);
    if (fd < 0) {
        answer(claim, errno == EADDRINUSE
            ? [NSString stringWithFormat:@"port %u is already in use on this Mac", number]
            : [NSString stringWithFormat:@"cannot open port %u on this Mac: %s", number, strerror(errno)]);
        return;
    }
    answer(claim, @"ok");
    struct pollfd items[2] = {{fd, POLLIN, 0}, {claim, POLLIN, 0}};
    while (poll(items, 2, -1) >= 0 || errno == EINTR) {
        // The guest sends nothing more. Any event here ends the claim.
        if (items[1].revents) break;
        for (int client; (client = accept(fd, NULL, NULL)) >= 0;) {
            struct sockaddr_in used;
            socklen_t size = sizeof used;
            int on = 1;
            if (filter && (getsockname(client, (struct sockaddr *)&used, &size)
                           || used.sin_addr.s_addr != address.s_addr)) {
                close(client);
                continue;
            }
            fcntl(client, F_SETFD, FD_CLOEXEC);
            setsockopt(client, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
            connect(client, (uint16_t)number);
        }
    }
    close(fd);
}
