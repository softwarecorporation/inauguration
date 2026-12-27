#include <stdio.h>

static int skip_space(int c) {
    while (c == ' ' || c == '\t' || c == '\r') c = getchar();
    return c;
}

static void calculate(int c) {
    long long left = 0, value = 0;
    int op = 0;
    for (int part = 0; part < 2; ++part) {
        int sign = c == '-' ? -1 : 1;
        if (c == '-' || c == '+') c = getchar();
        if (c < '0' || c > '9') goto invalid;
        value = 0;
        while (c >= '0' && c <= '9') {
            value = value * 10 + c - '0';
            if (value > 999999999) goto invalid;
            c = getchar();
        }
        value *= sign;
        c = skip_space(c);
        if (part == 0) {
            if (c == EOF || c == '\n') goto invalid;
            left = value;
            op = c;
            c = skip_space(getchar());
        }
    }
    if (c != EOF && c != '\n') goto invalid;
    switch (op) {
        case '+': printf("%lld\n", left + value); break;
        case '-': printf("%lld\n", left - value); break;
        case '*': printf("%lld\n", left * value); break;
        case '/':
            if (value == 0) puts("error: division by zero");
            else printf("%lld\n", left / value);
            break;
        default: goto invalid;
    }
    return;

invalid:
    while (c != EOF && c != '\n') c = getchar();
    puts("error: expected integer op integer");
}

int main(void) {
    int c;
    while ((c = skip_space(getchar())) != EOF) {
        if (c == '\n') continue;
        calculate(c);
        fflush(stdout);
    }
    return 0;
}
