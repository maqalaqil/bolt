#import <Foundation/Foundation.h>

// Read one DNS query with its 16-bit length from `fd`, let macOS resolve it and
// write the reply in the same form. Takes at most a few seconds.
void answerNameQuery(int fd);
