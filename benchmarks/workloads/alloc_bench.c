#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>

typedef struct {
    int64_t key;
    int64_t val;
    int64_t tag;
} Node;

static void update_node(Node *n, int64_t step) {
    n->key = (n->key + step * 3) & 2147483647LL;
    n->val = (n->val ^ (step * 7 + 13)) & 2147483647LL;
    n->tag = (n->tag + 1) & 1023;
}

int main(void) {
    int64_t acc = 0;
    int64_t i = 0;
    while (i < 3000000LL) {
        Node *b = (Node *)malloc(sizeof(Node));
        b->key = i;
        b->val = acc & 65535;
        b->tag = i & 255;
        update_node(b, i);
        acc = (acc + b->key + b->val + b->tag) & 2147483647LL;
        free(b);
        i += 1;
    }
    printf("%lld\n", (long long)acc);
    return 0;
}
