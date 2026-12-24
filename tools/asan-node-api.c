// AddressSanitizer does not see what Node.js does with an env or a reference that was freed, because
// Node.js is not built with it. So this library checks them in each call of a Node-API function.
//
// tools/asan.sh preloads it. napi-rs looks the functions up with dlsym(), and gets these instead.

#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int __asan_address_is_poisoned(const void *address);
void __asan_report_load1(const void *address);

// Enough for all of them: those with the most take 11
#define PARAMETERS void *a, void *b, void *c, void *d, void *e, void *f, void *g, void *h, void *i, void *j, void *k
#define ARGUMENTS a, b, c, d, e, f, g, h, i, j, k
typedef void *(*Function)(PARAMETERS);

typedef char Name[32];
// Functions whose second argument is freed at some time too
static const Name with_handle[] = {
    "napi_delete_reference",     "napi_reference_ref",           "napi_reference_unref",
    "napi_get_reference_value",  "napi_ref_threadsafe_function", "napi_unref_threadsafe_function",
    "napi_resolve_deferred",     "napi_reject_deferred",         "napi_delete_async_work",
    "napi_queue_async_work",     "napi_cancel_async_work",
};
// They take a double, which the functions below would lose
static const Name with_double[] = {"napi_create_double", "napi_create_date"};

#define COUNT(list) (sizeof(list) / sizeof *(list))
static int is_in(const char *name, const Name *list, size_t count) {
  while (count > 0 && strcmp(name, list[count - 1])) count--;
  return count > 0;
}

static struct {
  const char *name;
  Function function;
  int has_handle;
} known[256];

static void *call(int n, PARAMETERS) {
  // An env, or a threadsafe function
  const void *freed = __asan_address_is_poisoned(a) ? a : NULL;
  if (!freed && known[n].has_handle && b && __asan_address_is_poisoned(b)) freed = b;
  if (freed) {
    fprintf(stderr, "%s() with a freed %s\n", known[n].name, freed == a ? "env" : "handle");
    __asan_report_load1(freed);
  }
  return known[n].function(ARGUMENTS);
}

// One function for each entry of `known`
#define CALL(n) static void *call_##n(PARAMETERS) { return call(n, ARGUMENTS); }
#define NAME(n) call_##n,
#define ROW(X, n) X(n##0) X(n##1) X(n##2) X(n##3) X(n##4) X(n##5) X(n##6) X(n##7) \
  X(n##8) X(n##9) X(n##A) X(n##B) X(n##C) X(n##D) X(n##E) X(n##F)
#define ALL(X) ROW(X, 0x0) ROW(X, 0x1) ROW(X, 0x2) ROW(X, 0x3) ROW(X, 0x4) ROW(X, 0x5) ROW(X, 0x6) \
  ROW(X, 0x7) ROW(X, 0x8) ROW(X, 0x9) ROW(X, 0xA) ROW(X, 0xB) ROW(X, 0xC) ROW(X, 0xD) ROW(X, 0xE) ROW(X, 0xF)
ALL(CALL)
static const Function calls[COUNT(known)] = {ALL(NAME)};

static void *checked(const char *name, void *function) {
  static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
  static size_t count;
  pthread_mutex_lock(&lock);
  size_t n = 0;
  while (n < count && strcmp(known[n].name, name)) n++;
  if (n == COUNT(known)) {
    fprintf(stderr, "Too many functions for tools/asan-node-api.c\n");
    abort();
  }
  if (n == count) {
    known[n].name = strdup(name);
    known[n].function = (Function)function;
    known[n].has_handle = is_in(name, with_handle, COUNT(with_handle));
    count++;
  }
  pthread_mutex_unlock(&lock);
  return (void *)calls[n];
}

void *dlsym(void *restrict library, const char *restrict name) {
  static void *(*find)(void *, const char *);
  if (!find) find = dlvsym(RTLD_NEXT, "dlsym", "GLIBC_2.34");
  if (!find) find = dlvsym(RTLD_NEXT, "dlsym", "GLIBC_2.2.5");
  void *function = find(library, name);
  // Node.js itself looks up what the addon exports.
  int is_node_api = !strncmp(name, "napi_", 5) && strncmp(name, "napi_register_", 14);
  if (!function || !is_node_api || is_in(name, with_double, COUNT(with_double))) return function;
  return checked(name, function);
}
