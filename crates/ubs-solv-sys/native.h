#ifndef UBS_SOLV_NATIVE_H
#define UBS_SOLV_NATIVE_H

#include <stdint.h>

#include "evr.h"
#include "pool.h"
#include "poolarch.h"
#include "repo.h"
#include "repo_solv.h"
#include "repo_write.h"
#include "repo_rpmdb.h"
#include "repo_deb.h"
#include "repo_arch.h"
#include "repo_apk.h"
#include "solv_xfopen.h"
#include "util.h"
#include "testcase.h"
#include "pool_parserpmrichdep.h"
#include "chksum.h"

enum ubs_considered_mode {
  UBS_ORDERED,
  UBS_UNORDERED,
  UBS_UNFILTERED,
};

typedef struct ubs_keys {
  Id build_id, cookie, external, dod_url, direct_deps_end;
  Id dod_cookie, dod_resources, annotation, modules, obs_producer;
} ubs_keys;

typedef struct ubs_ids {
  const Id *data;
  int count;
} ubs_ids;

Pool *ubs_pool_create(ubs_keys *);
Id ubs_lookup_name(const Pool *, const char *, unsigned);
Id ubs_relation_id(int);
void ubs_set_disttype(Pool *, int);
void ubs_invalidate(Pool *);
Repo *ubs_repo(Pool *, Id);
Solvable *ubs_package(Pool *, Id);
const Reldep *ubs_relation(Pool *, Id);
int ubs_valid_dep(const Pool *, Id);
int ubs_considered(Pool *, Id);
int ubs_repo_has_key(Repo *, Id);

int ubs_load(Repo *, const unsigned char *, size_t);
int ubs_serialize(Repo *, unsigned char **, size_t *);
void ubs_buffer_free(unsigned char *);
Id ubs_import(Repo *, const char *, int);
const char *ubs_apk_v2_data_error(const char *, uint64_t *);
Id ubs_add_package(Repo *, Id, Id, Id, const ubs_ids *);
int ubs_set_checksum(Repo *, Id, Id, const char *, const char *);
void ubs_set_location(Repo *, Id, const char *, const char *);
void ubs_set_void(Repo *, Id, Id);
void ubs_lookup_idarray(Repo *, Id, Id, Queue *);
int ubs_key_is_source(Id);
ubs_ids ubs_package_deps(Solvable *, Id);
void ubs_create_whatprovides(Pool *, enum ubs_considered_mode);
ubs_ids ubs_providers(Pool *, Id);
void ubs_set_providers(Pool *, Id, Id *, int);

#endif
