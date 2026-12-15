#include <ubs.h>
#include <stdio.h>

int main(void)
{
    printf("compiled=%s runtime=%s\n", UBS_COMPILED_VERSION, ubs_runtime_version());
    return 0;
}
