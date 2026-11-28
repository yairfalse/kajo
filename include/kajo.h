#ifndef KAJO_H
#define KAJO_H

/* Borrow a NUL-terminated request for one call; free the returned JSON with kajo_free. */
char *kajo_call(const char *input);
void kajo_free(char *output);

#endif
