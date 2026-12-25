#include <stdint.h>
#include <stdio.h>

extern int64_t space_span(int64_t lower, int64_t upper, int64_t scale);

int main(void) {
    int64_t a = space_span(3, 17, 3);
    int64_t b = space_span(12, -5, 7);
    int64_t c = space_span(-2, 4294967296LL, 2);
    printf("%lld %lld %lld\n", (long long)a, (long long)b, (long long)c);
    return a != 42 || b != -119 || c != 8589934596LL;
}
