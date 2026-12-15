#include <stdio.h>
#include <ubs.h>

int main(void) {
    printf("compiled=%d runtime=%d\n", UBS_COMPILED, ubs_runtime());
    return 0;
}
