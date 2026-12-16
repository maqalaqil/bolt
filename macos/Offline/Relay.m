#import "Relay.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

enum { smallBuffer = 16 * 1024, largeBuffer = 256 * 1024 };

struct sockaddr_un privateAddress(const char *name) {
    struct sockaddr_un addr = {.sun_family = AF_UNIX, .sun_len = sizeof addr};
    strlcpy(addr.sun_path, name, sizeof addr.sun_path);
    return addr;
}

BOOL sameUser(int fd) {
    uid_t user;
    gid_t group;
    return !getpeereid(fd, &user, &group) && user == geteuid();
}

int listenPrivately(const char *name) {
    struct sockaddr_un addr = privateAddress(name);
    struct stat s;
    if (!lstat(name, &s) && (!S_ISSOCK(s.st_mode) || s.st_uid != geteuid() || unlink(name))) return -1;
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) return -1;
    // The folder is already private. umask(077) also covers the socket itself.
    if (bind(fd, (struct sockaddr *)&addr, sizeof addr) || listen(fd, 128)
        || fcntl(fd, F_SETFD, FD_CLOEXEC) || fcntl(fd, F_SETFL, O_NONBLOCK)) {
        close(fd);
        return -1;
    }
    return fd;
}

// One direction of a relay. Data waits in the buffer while the peer is busy,
// without blocking the opposite direction.
struct pipe {
    int from, to;
    size_t start, end, capacity;
    uint8_t *data;
    BOOL ended, closed;
};

static BOOL fill(struct pipe *p) {
    ssize_t n = read(p->from, p->data + p->end, p->capacity - p->end);
    if (n < 0) return errno == EAGAIN || errno == EINTR;
    if (!n) { p->ended = YES; return YES; }
    p->end += (size_t)n;
    // Most connections carry small requests. Grow only for bulk transfers.
    if (p->end == p->capacity && p->capacity < largeBuffer) {
        uint8_t *larger = realloc(p->data, largeBuffer);
        if (larger) { p->data = larger; p->capacity = largeBuffer; }
    }
    return YES;
}

static BOOL drain(struct pipe *p) {
    while (p->start < p->end) {
        ssize_t n = write(p->to, p->data + p->start, p->end - p->start);
        if (n < 0 && errno == EINTR) continue;
        if (n < 0) return errno == EAGAIN;
        p->start += (size_t)n;
    }
    p->start = p->end = 0;
    if (p->ended && !p->closed) {
        p->closed = YES;
        shutdown(p->to, SHUT_WR);
    }
    return YES;
}

// A client that only ended its input still accepts output. One that has gone
// away does not, and macOS reports that only when asked about writing.
static BOOL gone(int fd) {
    struct pollfd item = {fd, POLLOUT, 0};
    return poll(&item, 1, 0) > 0 && (item.revents & (POLLHUP | POLLERR)) && !(item.revents & POLLOUT);
}

void joinStreams(int left, int right) {
    struct pipe pipes[2] = {{.from = left, .to = right}, {.from = right, .to = left}};
    BOOL ok = YES;
    for (int i = 0; i < 2; ++i) {
        pipes[i].capacity = smallBuffer;
        pipes[i].data = malloc(smallBuffer);
        ok = ok && pipes[i].data && fcntl(pipes[i].from, F_SETFL, O_NONBLOCK) == 0;
    }
    while (ok && !(pipes[0].closed && pipes[1].closed)) {
        struct pollfd fds[2] = {{.fd = left}, {.fd = right}};
        BOOL half = pipes[0].ended || pipes[1].ended;
        for (int i = 0; i < 2; ++i) {
            if (!pipes[i].ended && pipes[i].end < pipes[i].capacity) fds[i].events |= POLLIN;
            if (pipes[i].start < pipes[i].end) fds[1 - i].events |= POLLOUT;
        }
        // An ended side keeps reporting its hang-up. Do not ask about it.
        for (int i = 0; i < 2; ++i) if (!fds[i].events) fds[i].fd = -1;
        int count = poll(fds, 2, half ? 2000 : -1);
        if (count < 0 && errno != EINTR) break;
        if (count <= 0) {
            if (pipes[0].ended && gone(left)) break;
            if (pipes[1].ended && gone(right)) break;
            continue;
        }
        for (int i = 0; ok && i < 2; ++i) {
            struct pipe *p = &pipes[i];
            if ((fds[i].revents & ~POLLOUT) && !p->ended && p->end < p->capacity) ok = fill(p);
            if (ok) ok = drain(p);
        }
    }
    free(pipes[0].data);
    free(pipes[1].data);
}
