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

enum { maxDatagram = 65535, maxConversations = 1024, flowBuffer = 256 * 1024, choices = 16, batch = 64 };
static const CFTimeInterval unanswered = 30, answered = 180;

typedef union {
    struct sockaddr any;
    struct sockaddr_in v4;
    struct sockaddr_in6 v6;
} Address;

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

static BOOL parseAddress(const char *text, Address *address) {
    memset(address, 0, sizeof *address);
    if (inet_pton(AF_INET, text, &address->v4.sin_addr) == 1) {
        address->v4.sin_len = sizeof address->v4;
        address->v4.sin_family = AF_INET;
        return YES;
    }
    address->v6.sin6_len = sizeof address->v6;
    address->v6.sin6_family = AF_INET6;
    return inet_pton(AF_INET6, text, &address->v6.sin6_addr) == 1;
}

static void setPort(Address *address, uint16_t port) {
    if (address->any.sa_family == AF_INET) address->v4.sin_port = htons(port);
    else address->v6.sin6_port = htons(port);
}

static uint16_t localPort(int fd) {
    Address address;
    socklen_t size = sizeof address;
    if (getsockname(fd, &address.any, &size)) return 0;
    return ntohs(address.any.sa_family == AF_INET ? address.v4.sin_port : address.v6.sin6_port);
}

static BOOL sameHost(const Address *a, const Address *b) {
    if (a->any.sa_family != b->any.sa_family) return NO;
    if (a->any.sa_family == AF_INET) return a->v4.sin_addr.s_addr == b->v4.sin_addr.s_addr;
    return IN6_ARE_ADDR_EQUAL(&a->v6.sin6_addr, &b->v6.sin6_addr);
}

// macOS lets ordinary users open ports below 1024 only on every address. Such
// a listener then drops the clients that did not use the requested address.
static int listenOn(int type, Address address, uint16_t port, BOOL *filter) {
    int family = address.any.sa_family, on = 1;
    int fd = socket(family, type, 0);
    if (fd < 0) return -1;
    setPort(&address, port);
    *filter = NO;
    if (type == SOCK_STREAM) setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof on);
    if (family == AF_INET6) setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &on, sizeof on);
    int result = bind(fd, &address.any, address.any.sa_len);
    if (result && errno == EACCES && type == SOCK_STREAM) {
        if (family == AF_INET) address.v4.sin_addr.s_addr = INADDR_ANY;
        else address.v6.sin6_addr = in6addr_any;
        *filter = YES;
        result = bind(fd, &address.any, address.any.sa_len);
    }
    if (result || (type == SOCK_STREAM && listen(fd, 1024))
        || fcntl(fd, F_SETFD, FD_CLOEXEC) || fcntl(fd, F_SETFL, O_NONBLOCK)) {
        int error = errno;
        close(fd);
        errno = error;
        return -1;
    }
    return fd;
}

// Open `count` addresses on one port. All of them or none.
static BOOL openAll(int type, const Address *hosts, int count, uint16_t port, int *fds, BOOL *filter) {
    for (int attempt = 0; attempt < (port ? 1 : choices); ++attempt) {
        uint16_t chosen = port;
        int opened = 0;
        for (; opened < count; ++opened) {
            fds[opened] = listenOn(type, hosts[opened], chosen, filter);
            if (fds[opened] < 0) {
                // This Mac has no IPv6.
                if (opened && errno == EAFNOSUPPORT) return YES;
                break;
            }
            if (!chosen) chosen = localPort(fds[opened]);
        }
        if (opened == count) return YES;
        int error = errno;
        while (opened--) { close(fds[opened]); fds[opened] = -1; }
        errno = error;
        if (error != EADDRINUSE) return NO;
    }
    return NO;
}

static void acceptAll(int fd, const Address *wanted, BOOL filter, void (^take)(int client)) {
    // Recheck the claim even when clients keep arriving during removal.
    for (int i = 0; i < batch; ++i) {
        int client = accept(fd, NULL, NULL);
        if (client < 0) break;
        Address used;
        socklen_t size = sizeof used;
        int on = 1;
        if (filter && (getsockname(client, &used.any, &size) || !sameHost(&used, wanted))) {
            close(client);
            continue;
        }
        fcntl(client, F_SETFD, FD_CLOEXEC);
        setsockopt(client, IPPROTO_TCP, TCP_NODELAY, &on, sizeof on);
        take(client);
    }
}

// One UDP client. The other end of its socket pair is relayed to the guest.
@interface Conversation : NSObject {
@public
    int fd, door;
    Address client;
    CFAbsoluteTime used;
    BOOL replied;
    NSMutableData *waiting, *arrived;
}
@end
@implementation Conversation
- (void)dealloc { close(fd); }
@end

static NSData *keyOf(int door, const Address *client) {
    NSMutableData *key = [NSMutableData dataWithBytes:client length:client->any.sa_len];
    [key appendBytes:&door length:sizeof door];
    return key;
}

static Conversation *converse(int door, const Address *client, void (^take)(int client)) {
    int pair[2], size = flowBuffer, on = 1;
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, pair)) return nil;
    for (int i = 0; i < 2; ++i) {
        fcntl(pair[i], F_SETFD, FD_CLOEXEC);
        fcntl(pair[i], F_SETFL, O_NONBLOCK);
        setsockopt(pair[i], SOL_SOCKET, SO_SNDBUF, &size, sizeof size);
        setsockopt(pair[i], SOL_SOCKET, SO_RCVBUF, &size, sizeof size);
        setsockopt(pair[i], SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof on);
    }
    Conversation *new = [Conversation new];
    new->fd = pair[0];
    new->door = door;
    new->client = *client;
    new->waiting = [NSMutableData data];
    new->arrived = [NSMutableData data];
    take(pair[1]);
    return new;
}

// Send what waits. NO when the guest has closed this conversation.
static BOOL flush(Conversation *c) {
    while (c->waiting.length) {
        ssize_t n = write(c->fd, c->waiting.bytes, c->waiting.length);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) return errno == EAGAIN;
        [c->waiting replaceBytesInRange:NSMakeRange(0, (NSUInteger)n) withBytes:NULL length:0];
    }
    return YES;
}

// Pass complete datagrams from the guest to the client.
static BOOL deliver(Conversation *c, uint8_t *buffer) {
    for (int i = 0; i < batch; ++i) {
        ssize_t n = read(c->fd, buffer, maxDatagram);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0 && errno == EAGAIN) return YES;
        if (n <= 0) return NO;
        [c->arrived appendBytes:buffer length:(NSUInteger)n];
        const uint8_t *bytes = c->arrived.bytes;
        NSUInteger done = 0, length = c->arrived.length;
        while (length - done >= 2) {
            NSUInteger size = (NSUInteger)bytes[done] << 8 | bytes[done + 1];
            if (length - done < 2 + size) break;
            // A datagram that cannot be sent is lost, as on any network.
            (void)sendto(c->door, bytes + done + 2, size, 0, &c->client.any, c->client.any.sa_len);
            done += 2 + size;
            c->replied = YES;
            c->used = CFAbsoluteTimeGetCurrent();
        }
        [c->arrived replaceBytesInRange:NSMakeRange(0, done) withBytes:NULL length:0];
    }
    return YES;
}

static void receive(int door, NSMutableDictionary<NSData *, Conversation *> *all, uint8_t *buffer,
                    void (^take)(int client)) {
    for (int i = 0; i < batch; ++i) {
        Address client;
        socklen_t size = sizeof client;
        ssize_t n = recvfrom(door, buffer, maxDatagram, 0, &client.any, &size);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) return;
        NSData *key = keyOf(door, &client);
        Conversation *c = all[key];
        if (!c) {
            if (all.count >= maxConversations || !(c = converse(door, &client, take))) continue;
            all[key] = c;
        }
        c->used = CFAbsoluteTimeGetCurrent();
        // A slow service loses datagrams. It never delays other clients.
        if (c->waiting.length) continue;
        uint8_t head[2] = {(uint8_t)(n >> 8), (uint8_t)n};
        [c->waiting appendBytes:head length:2];
        [c->waiting appendBytes:buffer length:(NSUInteger)n];
        if (!flush(c)) [all removeObjectForKey:key];
    }
}

static void serveDatagrams(int claim, const int *fds, int count, void (^take)(int client)) {
    NSMutableDictionary<NSData *, Conversation *> *all = [NSMutableDictionary dictionary];
    uint8_t *buffer = malloc(maxDatagram);
    while (buffer) @autoreleasepool {
        NSArray<NSData *> *keys = all.allKeys;
        struct pollfd items[3 + maxConversations];
        nfds_t used = 0;
        items[used++] = (struct pollfd){claim, POLLIN, 0};
        for (int i = 0; i < count; ++i) items[used++] = (struct pollfd){fds[i], POLLIN, 0};
        nfds_t first = used;
        for (NSData *key in keys) {
            Conversation *c = all[key];
            items[used++] = (struct pollfd){c->fd, (short)(POLLIN | (c->waiting.length ? POLLOUT : 0)), 0};
        }
        if (poll(items, used, keys.count ? 5000 : -1) < 0 && errno != EINTR) break;
        if (items[0].revents) break;
        CFAbsoluteTime now = CFAbsoluteTimeGetCurrent();
        for (NSUInteger i = 0; i < keys.count; ++i) {
            Conversation *c = all[keys[i]];
            BOOL open = now - c->used < (c->replied ? answered : unanswered);
            if (open && items[first + i].revents) open = flush(c) && deliver(c, buffer);
            if (!open) [all removeObjectForKey:keys[i]];
        }
        for (int i = 0; i < count; ++i) if (items[1 + i].revents) receive(fds[i], all, buffer, take);
    }
    free(buffer);
}

void servePortClaim(int claim, void (^connect)(int client, NSData *greeting)) {
    char line[96], protocol[4], host[INET6_ADDRSTRLEN], extra;
    unsigned port, dial;
    Address hosts[2];
    BOOL valid = readLine(claim, line, sizeof line)
        && sscanf(line, "%3[a-z] %45[0-9a-f.:*] %5u %5u%c", protocol, host, &port, &dial, &extra) == 4
        && port <= 65535 && dial && dial <= 65535;
    BOOL udp = valid && !strcmp(protocol, "udp"), everywhere = valid && !strcmp(host, "*");
    valid = valid && (udp || !strcmp(protocol, "tcp"));
    if (valid && everywhere) valid = parseAddress("0.0.0.0", &hosts[0]) && parseAddress("::", &hosts[1]);
    else if (valid) valid = parseAddress(host, &hosts[0]);
    if (!valid) {
        answer(claim, @"unsupported port request");
        return;
    }
    int fds[2] = {-1, -1};
    BOOL filter = NO;
    if (!openAll(udp ? SOCK_DGRAM : SOCK_STREAM, hosts, everywhere ? 2 : 1, (uint16_t)port, fds, &filter)) {
        if (errno == EADDRINUSE) answer(claim, @"used");
        else if (errno == EACCES && udp) answer(claim, @"macOS allows UDP ports below 1024 only on every address. Leave out the address.");
        else answer(claim, @(strerror(errno)));
        return;
    }
    int count = fds[1] >= 0 ? 2 : 1;
    uint8_t wire[3] = {udp, (uint8_t)(dial >> 8), (uint8_t)dial};
    NSData *greeting = [NSData dataWithBytes:wire length:sizeof wire];
    void (^take)(int) = ^(int client) { connect(client, greeting); };
    answer(claim, [NSString stringWithFormat:@"ok %u", localPort(fds[0])]);
    if (udp) serveDatagrams(claim, fds, count, take);
    else {
        struct pollfd items[3] = {{claim, POLLIN, 0}, {fds[0], POLLIN, 0}, {fds[1], POLLIN, 0}};
        while (poll(items, 1 + (nfds_t)count, -1) >= 0 || errno == EINTR) {
            // A release message, EOF or a failed connection ends the claim.
            if (items[0].revents) break;
            for (int i = 0; i < count; ++i) if (items[1 + i].revents) acceptAll(fds[i], &hosts[i], filter, take);
        }
    }
    // The guest waits for the end of the claim, so the port is free by then.
    for (int i = 0; i < count; ++i) close(fds[i]);
    // Consume the release marker before closing, without waiting for EOF.
    (void)recv(claim, line, sizeof line, MSG_DONTWAIT);
}
