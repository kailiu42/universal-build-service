#include <stdio.h>
#include <ubs.h>

int main(void)
{
    return printf("built=%s runtime=%s\n", UBS_VERSION, ubs_version()) < 0;
}
