static int fib(int n) {
    return n < 2 ? n : fib(n - 1) + fib(n - 2);
}

int main(void) {
    int x = fib(30);
    if (x != 832040) return 1;
    int a[65] = {0};
    long long total = 0;
    for (int batch = 0; batch < 4000; ++batch) {
        for (int i = 1; i <= 64; ++i) {
            x = (x * 251 + 17) % 65536;
            a[i] = x;
        }
        for (int i = 2; i <= 64; ++i) {
            int value = a[i], j = i;
            while (a[j - 1] > value) {
                a[j] = a[j - 1];
                --j;
            }
            a[j] = value;
        }
        for (int i = 1; i <= 64; ++i) total += i * a[i];
    }
    return x != 41512 || total != 360774808576LL;
}
