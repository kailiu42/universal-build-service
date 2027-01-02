/* SPDX-License-Identifier: Apache-2.0 */
#include <stdio.h>

const char *probe_message(void);

int main(void)
{
    return puts(probe_message()) == EOF;
}
