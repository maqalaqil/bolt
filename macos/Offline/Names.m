// Names for Linux, resolved by macOS itself. So VPN, per-domain and encrypted
// name servers work in containers as they do in other Mac programs.
#import "Names.h"
#include <dns_sd.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <unistd.h>

enum { headerSize = 12, maxQuery = 1024, maxReply = 65535, maxName = 255, querySeconds = 8 };
enum { noError = 0, formatError = 1, serverFailure = 2, noSuchName = 3, notImplemented = 4, anyType = 255 };

struct reply {
    uint8_t *data;
    size_t size;
    uint16_t records, type;
    uint8_t code;
    BOOL done;
};

static BOOL transferAll(int fd, uint8_t *data, size_t size, BOOL input) {
    for (size_t used = 0; used < size;) {
        ssize_t n = input ? read(fd, data + used, size - used) : write(fd, data + used, size - used);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return NO;
        used += (size_t)n;
    }
    return YES;
}

static void put16(uint8_t *to, size_t value) {
    to[0] = (uint8_t)(value >> 8);
    to[1] = (uint8_t)value;
}

static unsigned get16(const uint8_t *from) { return (unsigned)from[0] << 8 | from[1]; }

// The text form that dns_sd.h expects, with every special byte escaped.
// Returns the length of the name in the packet, or 0 for an invalid one.
static size_t nameText(const uint8_t *wire, size_t size, char text[kDNSServiceMaxDomainName]) {
    size_t at = 0, length = 0;
    while (at < size && at < maxName) {
        unsigned label = wire[at++];
        if (!label) {
            if (!length) text[length++] = '.';
            text[length] = 0;
            return at;
        }
        if (label > 63 || at + label > size) return 0;
        for (; label--; ++at) {
            // The longest escape, a dot and the end of the text.
            if (length + 6 > kDNSServiceMaxDomainName) return 0;
            uint8_t c = wire[at];
            if (c == '.' || c == '\\') { text[length++] = '\\'; text[length++] = (char)c; }
            else if (c > ' ' && c < 127) text[length++] = (char)c;
            else length += (size_t)snprintf(text + length, 5, "\\%03u", c);
        }
        text[length++] = '.';
    }
    return 0;
}

static size_t nameWire(const char *text, uint8_t wire[maxName]) {
    size_t start = 0, at = 1;
    if (!strcmp(text, ".")) text = "";
    for (; *text; ++text) {
        if (at >= maxName - 1) return 0;
        unsigned c = (uint8_t)*text;
        if (c == '.') {
            wire[start] = (uint8_t)(at - start - 1);
            start = at++;
            continue;
        }
        if (c == '\\') {
            c = (uint8_t)*++text;
            if (c >= '0' && c <= '9') {
                if (!text[1] || !text[2]) return 0;
                c = (c - '0') * 100 + (unsigned)(text[1] - '0') * 10 + (unsigned)(text[2] - '0');
                text += 2;
            }
            if (!c) return 0;
        }
        wire[at++] = (uint8_t)c;
    }
    if (at - start > 1) { wire[start] = (uint8_t)(at - start - 1); start = at++; }
    wire[start] = 0;
    return at;
}

static void DNSSD_API record(DNSServiceRef service, DNSServiceFlags flags, uint32_t interface,
                             DNSServiceErrorType error, const char *name, uint16_t type, uint16_t class,
                             uint16_t length, const void *data, uint32_t seconds, void *context) {
    (void)service; (void)interface;
    struct reply *reply = context;
    if (error) {
        // An alias without a record of this type is a complete answer.
        reply->code = error == kDNSServiceErr_NoSuchRecord ? noError
            : error == kDNSServiceErr_NoSuchName ? noSuchName : serverFailure;
        reply->done = YES;
        return;
    }
    uint8_t owner[maxName];
    size_t size = nameWire(name, owner);
    if ((flags & kDNSServiceFlagsAdd) && size && reply->size + size + 10 + length <= maxReply) {
        uint8_t *to = reply->data + reply->size;
        memcpy(to, owner, size);
        to += size;
        put16(to, type);
        put16(to + 2, class);
        put16(to + 4, seconds >> 16);
        put16(to + 6, seconds & 0xffff);
        put16(to + 8, length);
        memcpy(to + 10, data, length);
        reply->size += size + 10 + length;
        ++reply->records;
    }
    if (!(flags & kDNSServiceFlagsMoreComing) && (type == reply->type || reply->type == anyType)) reply->done = YES;
}

static void resolve(const char *name, uint16_t class, struct reply *reply) {
    DNSServiceRef service = NULL;
    reply->code = serverFailure;
    if (DNSServiceQueryRecord(&service, kDNSServiceFlagsReturnIntermediates | kDNSServiceFlagsTimeout, 0, name,
                              reply->type, class, record, reply)) return;
    reply->code = noError;
    CFAbsoluteTime end = CFAbsoluteTimeGetCurrent() + querySeconds;
    while (!reply->done) {
        double left = end - CFAbsoluteTimeGetCurrent();
        struct pollfd item = {DNSServiceRefSockFD(service), POLLIN, 0};
        int ready = left > 0 ? poll(&item, 1, (int)(left * 1000) + 1) : 0;
        if (ready < 0 && errno == EINTR) continue;
        if (ready <= 0 || DNSServiceProcessResult(service)) {
            reply->code = serverFailure;
            break;
        }
    }
    DNSServiceRefDeallocate(service);
}

void answerNameQuery(int fd) {
    uint8_t size[2], query[maxQuery];
    fcntl(fd, F_SETFL, 0); // Wait for input and output.
    if (!transferAll(fd, size, sizeof size, YES)) return;
    size_t length = get16(size);
    if (length < headerSize || length > maxQuery || !transferAll(fd, query, length, YES)) return;
    struct reply reply = {.data = malloc(maxReply), .size = headerSize, .code = formatError};
    if (!reply.data) return;
    char name[kDNSServiceMaxDomainName];
    size_t used = get16(query + 4) == 1 ? nameText(query + headerSize, length - headerSize, name) : 0;
    BOOL valid = !(query[2] & 0x80) && used && headerSize + used + 4 <= length;
    if (valid) {
        const uint8_t *question = query + headerSize + used;
        memcpy(reply.data + headerSize, query + headerSize, used + 4);
        reply.size += used + 4;
        reply.type = (uint16_t)get16(question);
        if (query[2] & 0x78) reply.code = notImplemented;
        else resolve(name, (uint16_t)get16(question + 2), &reply);
    }
    memset(reply.data, 0, headerSize);
    memcpy(reply.data, query, 2);
    reply.data[2] = (uint8_t)(0x80 | (query[2] & 0x79)); // A reply with the same operation.
    reply.data[3] = (uint8_t)(0x80 | reply.code); // Recursion is available.
    put16(reply.data + 4, valid);
    put16(reply.data + 6, reply.records);
    put16(size, reply.size);
    if (transferAll(fd, size, sizeof size, NO)) transferAll(fd, reply.data, reply.size, NO);
    free(reply.data);
}
