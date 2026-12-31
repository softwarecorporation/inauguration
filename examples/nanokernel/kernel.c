static void serial(int byte) {
    __asm__ volatile ("outb %0, %1" : : "a"((unsigned char)byte), "d"((unsigned short)0x3f8));
}

static int dispatch(int id, int remaining) {
    serial(id);
    serial('0' + remaining);
    return remaining - 1;
}

int main(void) {
    int a = 3, b = 2;
    while (a + b > 0) {
        if (a > 0) a = dispatch('A', a);
        if (b > 0) b = dispatch('B', b);
    }
    serial('\n');
    return 0;
}
