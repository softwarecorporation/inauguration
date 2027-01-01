#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <unistd.h>

static int64_t recurrence(int64_t x) {
    for (int64_t i = 0; i < 6000003; ++i) {
        x = (x * 48271 + i) % 2147483647;
    }
    return x;
}

static bool is_prime(int64_t n) {
    for (int64_t d = 2; d * d <= n; ++d) {
        if (n % d == 0) return false;
    }
    return true;
}

static int64_t count_primes(int64_t limit) {
    int64_t count = 0;
    for (int64_t n = 2; n <= limit; ++n) {
        if (is_prime(n)) ++count;
    }
    return count;
}

int main(void) {
    int mode = getchar();
    int64_t seed = getchar();
    int64_t answer = mode == 0 ? recurrence(seed) : count_primes(400000 + seed * 997);
    write(1, &answer, sizeof(answer));
    return 0;
}
