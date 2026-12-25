public class Main {
    static boolean isPrime(int n) {
        for (int i = 2; i * i <= n; i++) {
            if (n % i == 0) return false;
        }
        return true;
    }

    public static void main(String[] args) {
        int count = 0;
        for (int n = 2; n <= 500000; n++) {
            if (isPrime(n)) count++;
        }
        if (count != 41538) System.exit(1);
    }
}
