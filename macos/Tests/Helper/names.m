// Run with: clang -fobjc-arc -framework Foundation Offline/Names.m Tests/Helper/names.m -o /tmp/t && /tmp/t
// Needs no network: macOS itself knows localhost.
#import "../../Offline/Names.h"
#include <assert.h>
#include <sys/socket.h>
#include <unistd.h>

static NSData *ask(NSData *query) {
    int pair[2];
    assert(!socketpair(AF_UNIX, SOCK_STREAM, 0, pair));
    uint8_t size[2] = {(uint8_t)(query.length >> 8), (uint8_t)query.length}, buffer[4096];
    assert(write(pair[0], size, 2) == 2 && write(pair[0], query.bytes, query.length) == (ssize_t)query.length);
    shutdown(pair[0], SHUT_WR);
    answerNameQuery(pair[1]);
    close(pair[1]);
    NSMutableData *reply = [NSMutableData data];
    for (ssize_t n; (n = read(pair[0], buffer, sizeof buffer)) > 0;) [reply appendBytes:buffer length:(NSUInteger)n];
    close(pair[0]);
    if (!reply.length) return nil;
    const uint8_t *bytes = reply.bytes;
    assert(reply.length == 2 + ((NSUInteger)bytes[0] << 8 | bytes[1]));
    return [reply subdataWithRange:NSMakeRange(2, reply.length - 2)];
}

int main(void) {
    @autoreleasepool {
        char query[] = "\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x09localhost\x00\x00\x01\x00\x01";
        NSData *good = [NSData dataWithBytes:query length:sizeof query - 1];
        const uint8_t *reply = ask(good).bytes;
        assert(reply && !memcmp(reply, "\x12\x34\x81\x80\x00\x01\x00\x01", 8));
        assert(!memcmp(reply + 12, query + 12, good.length - 12)); // the question
        const uint8_t *record = reply + good.length;
        assert(!memcmp(record, "\x09localhost\x00\x00\x01\x00\x01", 15));
        assert(!memcmp(record + 19, "\x00\x04\x7f\x00\x00\x01", 6));
        // A short packet has no reply. A broken question has an error.
        assert(!ask([good subdataWithRange:NSMakeRange(0, 11)]));
        for (NSUInteger size = 12; size < good.length; ++size) {
            const uint8_t *error = ask([good subdataWithRange:NSMakeRange(0, size)]).bytes;
            assert(error && (error[3] & 15) == 1);
        }
        query[12] = (char)0xc0; // a compressed name
        reply = ask([NSData dataWithBytes:query length:sizeof query - 1]).bytes;
        assert(reply && (reply[3] & 15) == 1);
        puts("Name queries passed.");
    }
    return 0;
}
