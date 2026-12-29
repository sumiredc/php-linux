// 公開するヘッダーと .so を、C から使う。
//   program errors        ワーカーのないディレクトリの .so で、エラーになる使い方をする
//   program dying-worker  実行中に終わる偽のワーカーを使う
//   program stuck-worker  何もしない偽のワーカーを使い、期限と close の待ち時間を確かめる
//   program vm            VM を動かす
// プロセス全体の状態 (fd、子プロセス、シグナル) を変えて確かめる物も、ここに置く。

#define _GNU_SOURCE
#include "php_linux_sandbox.h"

#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <pthread.h>
#include <signal.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHECK(condition)                                                       \
    do {                                                                       \
        if (!(condition)) {                                                    \
            fprintf(stderr, "%s:%d: %s (errno %d)\n", __FILE__, __LINE__,      \
                    #condition, errno);                                        \
            _exit(1);                                                          \
        }                                                                      \
    } while (0)

// 結果を解放し、メタデータが text を含むかを返す
static int has(sandbox_result *result, const char *text) {
    CHECK(result != NULL);
    size_t len = 0;
    const char *meta = sandbox_result_meta(result, &len);
    CHECK(meta != NULL && len > 0);
    int found = memmem(meta, len, text, strlen(text)) != NULL;
    if (!found) {
        fprintf(stderr, "%.*s\n", (int)len, meta);
    }
    sandbox_result_free(result);
    return found;
}

static sandbox_result *run(sandbox_session *session, const char *request) {
    return sandbox_exec(session, request, strlen(request), NULL, 0);
}

static sandbox_session *open_session(void) {
    sandbox_session *session = NULL;
    CHECK(has(sandbox_open("{}", 2, &session), "\"status\":\"ok\""));
    CHECK(session != NULL);
    return session;
}

static void check_works(sandbox_session *session) {
    sandbox_result *result = run(session, "{\"command\":[\"id\",\"-u\"]}");
    size_t len = 0;
    const char *out = sandbox_result_stdout(result, &len);
    CHECK(len == 5 && memcmp(out, "1000\n", 5) == 0);
    CHECK(has(result, "\"status\":\"exited\",\"exit_code\":0"));
}

static int count_fds(void) {
    DIR *dir = opendir("/proc/self/fd");
    CHECK(dir != NULL);
    int count = 0;
    while (readdir(dir) != NULL) {
        count++;
    }
    closedir(dir);
    return count;
}

static void check_no_children(void) {
    errno = 0;
    CHECK(waitpid(-1, NULL, WNOHANG) == -1 && errno == ECHILD);
}

static void errors(void) {
    const char *invalid = "\"status\":\"invalid_request\"";
    int fds = count_fds();

    CHECK(sandbox_abi_version() == SANDBOX_ABI_VERSION);
    CHECK(strlen(sandbox_version()) > 0);
    sandbox_close(NULL);
    sandbox_result_free(NULL);

    CHECK(has(run(NULL, "{\"command\":[\"true\"]}"), invalid));
    CHECK(has(sandbox_exec(NULL, NULL, 0, NULL, 0), invalid));
    CHECK(has(sandbox_write_file(NULL, "/a", 2, "", 0), invalid));
    CHECK(has(sandbox_read_file(NULL, "/a", 2, 1), invalid));
    CHECK(has(sandbox_open("{}", 2, NULL), invalid));

    const char *configs[] = {"", "{", "[]", "{\"x\":1}", "{\"jit\":true}", "{\"timeout_ms\":1}",
                             "{\"boot_timeout_ms\":0}", "{\"session_timeout_ms\":1}",
                             "{\"image\":\"/a\"}"};
    for (size_t i = 0; i < sizeof configs / sizeof *configs; i++) {
        sandbox_session *session = (sandbox_session *)&fds;
        CHECK(has(sandbox_open(configs[i], strlen(configs[i]), &session), invalid));
        CHECK(session == NULL);
    }
    sandbox_session *session = (sandbox_session *)&fds;
    CHECK(has(sandbox_open(NULL, 2, &session), invalid));
    CHECK(session == NULL);
    CHECK(has(sandbox_open("{}", SIZE_MAX, &session), "の長さが正しくない"));

    sandbox_result *result = sandbox_open("{}", 2, &session);
    CHECK(session == NULL);
    // 長さが 0 でも NULL にならない
    size_t len = 1;
    CHECK(sandbox_result_stdout(result, &len) != NULL && len == 0);
    CHECK(sandbox_result_stderr(result, NULL) != NULL);
    CHECK(has(result, "\"status\":\"engine_error\""));

    CHECK(count_fds() == fds);
    check_no_children();
}

// 相手がいない通信路に書いても、SIGPIPE で落ちない
static void dying_worker(void) {
    static char input[4 << 20];
    sandbox_session *session = open_session();
    const char *request = "{\"command\":[\"a\"]}";
    CHECK(has(sandbox_exec(session, request, strlen(request), input, sizeof input),
              "\"status\":\"engine_error\""));
    sandbox_close(session);
    check_no_children();
}

static double now_ms(void) {
    struct timespec time;
    clock_gettime(CLOCK_MONOTONIC, &time);
    return (double)time.tv_sec * 1e3 + (double)time.tv_nsec / 1e6;
}

static void on_alarm(int signal) { (void)signal; }

// SIGKILL を送る手段を、このプロセスから奪う
static void forbid_kill(void) {
    struct sock_filter code[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_pidfd_send_signal, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sock_fprog filter = {sizeof code / sizeof *code, code};
    CHECK(prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0);
    CHECK(prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &filter) == 0);
}

static void stuck_worker(void) {
    const char *request = "{\"command\":[\"a\"],\"timeout_ms\":300}";
    const char *timeout = "\"status\":\"timeout\"";

    // シグナルが届き続けても、期限は延びない
    struct sigaction action = {.sa_handler = on_alarm};
    CHECK(sigaction(SIGALRM, &action, NULL) == 0);
    struct itimerval timer = {{0, 1000}, {0, 1000}}, off = {{0, 0}, {0, 0}};
    sandbox_session *session = open_session();
    CHECK(setitimer(ITIMER_REAL, &timer, NULL) == 0);
    double start = now_ms();
    CHECK(has(run(session, request), timeout));
    double took = now_ms() - start;
    CHECK(setitimer(ITIMER_REAL, &off, NULL) == 0);
    CHECK(took >= 300 && took < 2300);
    sandbox_close(session);
    check_no_children();

    // SIGKILL しても終わらないワーカーの代わり。待つのは 2 秒までで、後から close で回収できる
    session = open_session();
    sandbox_session *other = open_session();
    forbid_kill();
    start = now_ms();
    CHECK(has(run(session, request), timeout));
    took = now_ms() - start;
    CHECK(took >= 2300 && took < 3300);
    start = now_ms();
    sandbox_close(other);
    took = now_ms() - start;
    CHECK(took >= 2000 && took < 3000);

    FILE *file = fopen("/proc/thread-self/children", "r");
    int pids[2] = {0, 0};
    CHECK(file != NULL && fscanf(file, "%d %d", &pids[0], &pids[1]) == 2);
    fclose(file);
    CHECK(kill(pids[0], SIGKILL) == 0 && kill(pids[1], SIGKILL) == 0);
    sandbox_close(session);
    // 閉じたときに回収を諦めた 1 つだけが残る
    CHECK(waitpid(-1, NULL, 0) == pids[1]);
    check_no_children();
}

static void commands(void) {
    sandbox_session *session = open_session();
    check_works(session);

    // 途中の NUL も、そのまま往復する
    const char *cat = "{\"command\":[\"cat\"]}";
    sandbox_result *result = sandbox_exec(session, cat, strlen(cat), "a\0\xff\n", 4);
    size_t len = 0;
    const char *out = sandbox_result_stdout(result, &len);
    CHECK(len == 4 && memcmp(out, "a\0\xff\n", 4) == 0);
    CHECK(has(result, "\"exit_code\":0"));

    CHECK(has(run(session, "{\"command\":[\"sh\",\"-c\",\"exit 3\"]}"), "\"exit_code\":3"));
    CHECK(has(run(session, "{\"command\":[\"sh\",\"-c\",\"kill -9 $$\"]}"),
              "\"status\":\"signaled\",\"exit_code\":null,\"signal\":9"));
    CHECK(has(sandbox_write_file(session, "/work/f", 7, "a\0\xff\n", 4), "\"status\":\"ok\""));
    result = sandbox_read_file(session, "/work/f", 7, 4);
    out = sandbox_result_stdout(result, &len);
    CHECK(len == 4 && memcmp(out, "a\0\xff\n", 4) == 0);
    CHECK(has(result, "\"status\":\"ok\""));
    CHECK(has(sandbox_write_file(session, "/work/f", 7, NULL, 0), "\"status\":\"ok\""));
    CHECK(has(sandbox_read_file(session, "/work/f", 7, 0), "\"status\":\"ok\""));

    // VM が残る失敗
    CHECK(has(sandbox_write_file(session, "/work/f", 7, NULL, 1), "\"code\":\"invalid_request\""));
    CHECK(has(sandbox_read_file(session, NULL, 1, 0), "\"code\":\"invalid_request\""));
    CHECK(has(sandbox_read_file(session, "/work/g", 7, 0),
              "\"session_alive\":true,\"error\":{\"code\":\"not_found\""));
    result = run(session, "{\"command\":[\"missing\"]}");
    CHECK(has(result, "\"status\":\"start_failed\""));
    result = run(session, "{\"command\":[]}");
    CHECK(has(result, "\"session_alive\":true,\"error\":{\"code\":\"invalid_request\""));
    result = sandbox_exec(session, cat, strlen(cat), NULL, 1);
    CHECK(has(result, "\"session_alive\":true,\"error\":{\"code\":\"invalid_request\""));
    check_works(session);
    sandbox_close(session);
}

static void forked_child(void) {
    sandbox_session *session = open_session();
    pid_t child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        sandbox_result *result = run(session, "{\"command\":[\"true\"]}");
        CHECK(has(result, "\"status\":\"invalid_request\""));
        sandbox_close(session);
        _exit(0);
    }
    int status = 0;
    CHECK(waitpid(child, &status, 0) == child && status == 0);
    check_works(session);

    // 子が閉じずに fd を持ち続けていても、親は閉じられる
    child = fork();
    CHECK(child >= 0);
    if (child == 0) {
        pause();
        _exit(0);
    }
    sandbox_close(session);
    CHECK(kill(child, SIGKILL) == 0 && waitpid(child, NULL, 0) == child);
}

static int compare(const void *a, const void *b) {
    double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}

static void cycles(void) {
    enum { COUNT = 25 };
    double times[3][COUNT];
    for (int i = 0; i < COUNT; i++) {
        double start = now_ms();
        sandbox_session *session = open_session();
        double opened = now_ms();
        check_works(session);
        double executed = now_ms();
        sandbox_close(session);
        times[0][i] = opened - start;
        times[1][i] = executed - opened;
        times[2][i] = now_ms() - executed;
    }
    for (int i = 0; i < 3; i++) {
        qsort(times[i], COUNT, sizeof(double), compare);
    }
    printf("%d 回の中央値: open %.1f ms, exec %.1f ms, close %.1f ms\n", COUNT,
           times[0][COUNT / 2], times[1][COUNT / 2], times[2][COUNT / 2]);
}

static void *reap_everything(void *stop) {
    while (!__atomic_load_n((int *)stop, __ATOMIC_ACQUIRE)) {
        waitpid(-1, NULL, WNOHANG);
    }
    return NULL;
}

// 他のコードが先に回収しても、エラーにならず、止まりもしない
static void reaped_by_others(void) {
    CHECK(signal(SIGCHLD, SIG_IGN) != SIG_ERR);
    sandbox_session *session = open_session();
    check_works(session);
    sandbox_close(session);
    check_no_children();
    CHECK(signal(SIGCHLD, SIG_DFL) != SIG_ERR);

    int stop = 0;
    pthread_t thread;
    CHECK(pthread_create(&thread, NULL, reap_everything, &stop) == 0);
    for (int i = 0; i < 5; i++) {
        session = open_session();
        check_works(session);
        sandbox_close(session);
    }
    __atomic_store_n(&stop, 1, __ATOMIC_RELEASE);
    CHECK(pthread_join(thread, NULL) == 0);
}

// 標準入出力と、ワーカーに渡す番号の fd (3 と 4) が空いていても、.so は使わない。
// 移した後も close-on-exec が付いている
static void closed_standard_streams(void) {
    int saved[3];
    for (int fd = 0; fd < 3; fd++) {
        saved[fd] = fcntl(fd, F_DUPFD_CLOEXEC, 10);
        CHECK(saved[fd] >= 10);
    }
    for (int fd = 0; fd < 5; fd++) {
        close(fd);
    }
    enum { MAX_FD = 256 };
    int before[MAX_FD];
    for (int fd = 0; fd < MAX_FD; fd++) {
        before[fd] = fcntl(fd, F_GETFD);
    }
    sandbox_session *session = open_session();
    int added = 0;
    for (int fd = 0; fd < MAX_FD; fd++) {
        int flags = fcntl(fd, F_GETFD);
        if (before[fd] == -1 && flags != -1) {
            CHECK(fd > 4 && (flags & FD_CLOEXEC) != 0);
            added++;
        }
    }
    CHECK(added == 2); // 通信路と pidfd。イメージは残さない
    check_works(session);
    sandbox_close(session);
    for (int fd = 0; fd < 3; fd++) {
        CHECK(dup2(saved[fd], fd) == fd);
        close(saved[fd]);
    }
}

// fd が足りないときは、どの段階で失敗しても、起動しかけた物を残さない
static void few_descriptors(void) {
    struct rlimit old;
    CHECK(getrlimit(RLIMIT_NOFILE, &old) == 0);
    int first = fcntl(0, F_DUPFD_CLOEXEC, 4); // 空いている最小の番号
    close(first);
    int opened = 0;
    for (int spare = 0; !opened; spare++) {
        CHECK(spare < 10);
        struct rlimit limit = {(rlim_t)(first + spare), old.rlim_max};
        CHECK(setrlimit(RLIMIT_NOFILE, &limit) == 0);
        sandbox_session *session = NULL;
        sandbox_result *result = sandbox_open("{}", 2, &session);
        opened = session != NULL;
        CHECK(has(result, opened ? "\"status\":\"ok\"" : "\"status\":\"engine_error\""));
        sandbox_close(session);
        check_no_children();
    }
    CHECK(setrlimit(RLIMIT_NOFILE, &old) == 0);
}

int main(int argc, char **argv) {
    CHECK(argc == 2);
    if (strcmp(argv[1], "errors") == 0) {
        errors();
        return 0;
    }
    if (strcmp(argv[1], "dying-worker") == 0) {
        dying_worker();
        return 0;
    }
    if (strcmp(argv[1], "stuck-worker") == 0) {
        stuck_worker();
        return 0;
    }
    CHECK(strcmp(argv[1], "vm") == 0);
    void (*tests[])(void) = {commands,         forked_child,           cycles,
                             reaped_by_others, closed_standard_streams,
                             few_descriptors};
    int fds = count_fds();
    for (size_t i = 0; i < sizeof tests / sizeof *tests; i++) {
        tests[i]();
        CHECK(count_fds() == fds);
        check_no_children();
    }
    return 0;
}
