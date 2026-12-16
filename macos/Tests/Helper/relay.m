// Run with: clang -fobjc-arc -framework Foundation Offline/Relay.m Tests/Helper/relay.m -o /tmp/t && /tmp/t
#import "../../Offline/Relay.h"
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CHECK(condition) do { if (!(condition)) { fprintf(stderr, "line %d: " #condition "\n", __LINE__); exit(1); } } while (0)

static dispatch_group_t relay(int client[2], int server[2]) {
    CHECK(!socketpair(AF_UNIX, SOCK_STREAM, 0, client) && !socketpair(AF_UNIX, SOCK_STREAM, 0, server));
    dispatch_group_t group = dispatch_group_create();
    int left = client[1], right = server[0];
    dispatch_group_async(group, dispatch_get_global_queue(0, 0), ^{
        joinStreams(left, right);
        close(left);
        close(right);
    });
    return group;
}

static size_t readAll(int fd, uint8_t *buffer, size_t size) {
    size_t total = 0;
    for (ssize_t n; total < size && (n = read(fd, buffer + total, size - total)) > 0;) total += (size_t)n;
    return total;
}

int main(void) {
    signal(SIGPIPE, SIG_IGN);
    enum { size = 5 << 20 };
    uint8_t *sent = malloc(size), *received = malloc(size + 1);
    arc4random_buf(sent, size);
    int client[2], server[2];

    // A client that ends its input still receives everything sent afterwards.
    dispatch_group_t group = relay(client, server);
    int input = client[0];
    dispatch_async(dispatch_get_global_queue(0, 0), ^{
        for (size_t done = 0; done < size;) done += (size_t)write(input, sent + done, size - done);
        shutdown(input, SHUT_WR);
    });
    CHECK(readAll(server[1], received, size + 1) == size && !memcmp(sent, received, size));
    int output = server[1];
    dispatch_async(dispatch_get_global_queue(0, 0), ^{
        for (size_t done = 0; done < size;) done += (size_t)write(output, sent + done, size - done);
        close(output);
    });
    CHECK(readAll(client[0], received, size + 1) == size && !memcmp(sent, received, size));
    CHECK(!dispatch_group_wait(group, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC)));
    close(client[0]);

    // A client that disappears while waiting for events releases the server.
    group = relay(client, server);
    close(client[0]);
    CHECK(!dispatch_group_wait(group, dispatch_time(DISPATCH_TIME_NOW, 6 * NSEC_PER_SEC)));
    CHECK(read(server[1], received, 1) == 0);
    close(server[1]);

    // Private sockets replace stale sockets and never other files.
    char folder[] = "/tmp/bolt-relay-XXXXXX";
    CHECK(mkdtemp(folder) && !chdir(folder));
    int first = listenPrivately("a.sock"), second = listenPrivately("a.sock");
    CHECK(first >= 0 && second >= 0);
    int file = open("b.sock", O_CREAT | O_WRONLY, 0600);
    CHECK(file >= 0 && write(file, "x", 1) == 1 && listenPrivately("b.sock") < 0);
    struct stat s;
    CHECK(!stat("b.sock", &s) && s.st_size == 1);
    unlink("a.sock");
    unlink("b.sock");
    rmdir(folder);
    puts("Relay passed half-close, bulk transfer, lost client and socket ownership checks.");
    return 0;
}
