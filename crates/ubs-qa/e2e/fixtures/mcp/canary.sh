#!/bin/sh
printf 'Authorization: %s %s\n' Bearer 'ubs-mcp-canary-token-33d6eeaf6c01776beb36'
printf -- '-----%s PRIVATE KEY-----\n%s\n-----%s PRIVATE KEY-----\n' \
    BEGIN 'dWJzLW1jcC1jYW5hcnktcGVtLW5vdC1hLWtleQ==' END
