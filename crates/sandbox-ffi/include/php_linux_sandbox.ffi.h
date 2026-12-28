#define FFI_SCOPE "PHP_LINUX_SANDBOX"
#define FFI_LIB "@FFI_LIB@"

typedef struct sandbox_result sandbox_result;

typedef struct sandbox_session sandbox_session;

const char *sandbox_version(void);

uint32_t sandbox_abi_version(void);

sandbox_result *sandbox_open(const char *config_json, size_t config_len, sandbox_session **out);

sandbox_result *sandbox_exec(sandbox_session *session,
                             const char *request_json,
                             size_t request_len,
                             const char *stdin_data,
                             size_t stdin_len);

sandbox_result *sandbox_write_file(sandbox_session *session,
                                   const char *path,
                                   size_t path_len,
                                   const char *data,
                                   size_t data_len);

sandbox_result *sandbox_read_file(sandbox_session *session,
                                  const char *path,
                                  size_t path_len,
                                  size_t max_bytes);

void sandbox_close(sandbox_session *session);

char *sandbox_result_meta(const sandbox_result *result, size_t *len);

char *sandbox_result_stdout(const sandbox_result *result, size_t *len);

char *sandbox_result_stderr(const sandbox_result *result, size_t *len);

void sandbox_result_free(sandbox_result *result);
