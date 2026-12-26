#ifndef ICHOR_RT_H
#define ICHOR_RT_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Process startup argument registration */
void ichor_rt_init_args(int argc, char** argv);

/* Memory & raw buffer interop */
uint64_t ichor_rt_alloc(int64_t size);
uint64_t ichor_rt_realloc(uint64_t ptr, int64_t new_size);
void ichor_rt_free(uint64_t ptr);
int64_t ichor_rt_read_u8(uint64_t ptr, int64_t idx);
void ichor_rt_write_u8(uint64_t ptr, int64_t idx, int64_t val);
int64_t ichor_rt_read_i64(uint64_t ptr, int64_t idx);
void ichor_rt_write_i64(uint64_t ptr, int64_t idx, int64_t val);
void ichor_rt_memcpy(uint64_t dst, uint64_t src, int64_t len);
void ichor_rt_memset(uint64_t dst, int64_t val, int64_t len);

/* C-string interop helpers */
int64_t ichor_rt_cstr_len(const uint8_t* s);
uint64_t ichor_rt_cstr_ptr(const uint8_t* s);

/* CLI arguments, environment variables, and working directory */
int64_t ichor_rt_argc(void);
int64_t ichor_rt_argv_len(int64_t idx);
int64_t ichor_rt_argv_copy(int64_t idx, uint64_t dst, int64_t cap);
int64_t ichor_rt_getenv_len(uint64_t name_ptr, int64_t name_len);
int64_t ichor_rt_getenv_copy(uint64_t name_ptr, int64_t name_len, uint64_t dst, int64_t cap);
int64_t ichor_rt_getcwd(uint64_t dst, int64_t cap);

/* Process lifecycle & native command execution */
void ichor_rt_exit(int64_t code);
int64_t ichor_rt_exec(uint64_t cmd_ptr, int64_t cmd_len);
int64_t ichor_rt_pid(void);

/* Filesystem & stdio (POSIX fd 0=stdin, 1=stdout, 2=stderr) */
int64_t ichor_rt_open(uint64_t path_ptr, int64_t path_len, int64_t flags, int64_t mode);
int64_t ichor_rt_close(int64_t fd);
int64_t ichor_rt_read(int64_t fd, uint64_t buf_ptr, int64_t len);
int64_t ichor_rt_write(int64_t fd, uint64_t buf_ptr, int64_t len);
int64_t ichor_rt_file_size(int64_t fd);
int64_t ichor_rt_file_exists(uint64_t path_ptr, int64_t path_len);
int64_t ichor_rt_unlink(uint64_t path_ptr, int64_t path_len);
int64_t ichor_rt_last_errno(void);

#ifdef __cplusplus
}
#endif

#endif /* ICHOR_RT_H */
