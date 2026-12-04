// Threads: creation and join, mutexes, condition variables, semaphores,
// barriers, rwlocks, once, thread-local storage, atomics, timeouts,
// signals to threads, per-thread masks, fork and exit from a threaded
// process. Only the main thread prints; the expected output comes from
// qemu-riscv64.
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <semaphore.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static pid_t gettid_(void) { return (pid_t)syscall(SYS_gettid); }

// ---- Create and join; thread ids.
static pid_t worker_pid, worker_tid;
static void *ids(void *arg) {
    worker_pid = getpid();
    worker_tid = gettid_();
    return (void *)((long)arg * 2);
}

static void *sum_range(void *arg) {
    long n = (long)arg, s = 0;
    for (long i = 1; i <= n; i++) s += i;
    return (void *)s;
}

// ---- Mutex and atomics under contention.
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static long counter;
static long atomic_counter;
static void *increment(void *arg) {
    (void)arg;
    for (int i = 0; i < 20000; i++) {
        pthread_mutex_lock(&lock);
        counter++;
        pthread_mutex_unlock(&lock);
        __atomic_fetch_add(&atomic_counter, 1, __ATOMIC_SEQ_CST);
    }
    return NULL;
}

// ---- Condition variable: a bounded queue.
#define QSIZE 4
static int queue[QSIZE], q_head, q_len;
static pthread_cond_t not_empty = PTHREAD_COND_INITIALIZER;
static pthread_cond_t not_full = PTHREAD_COND_INITIALIZER;
static void *producer(void *arg) {
    (void)arg;
    for (int i = 1; i <= 200; i++) {
        pthread_mutex_lock(&lock);
        while (q_len == QSIZE) pthread_cond_wait(&not_full, &lock);
        queue[(q_head + q_len++) % QSIZE] = i;
        pthread_cond_signal(&not_empty);
        pthread_mutex_unlock(&lock);
    }
    return NULL;
}

// ---- Thread-local storage and once.
static __thread int tls_value = 5;
static int once_runs;
static pthread_once_t once = PTHREAD_ONCE_INIT;
static void init_once(void) { once_runs++; }
static void *tls_worker(void *arg) {
    pthread_once(&once, init_once);
    tls_value += (int)(long)arg;
    return (void *)(long)tls_value;
}

// ---- Semaphore and detached threads.
static sem_t sem;
static void *poster(void *arg) {
    (void)arg;
    sem_post(&sem);
    return NULL;
}

// ---- Barrier and rwlock.
static pthread_barrier_t barrier;
static pthread_rwlock_t rw = PTHREAD_RWLOCK_INITIALIZER;
static int shared_value, phase_ok = 1;
static void *barrier_worker(void *arg) {
    int me = (int)(long)arg;
    pthread_rwlock_wrlock(&rw);
    shared_value += me;
    pthread_rwlock_unlock(&rw);
    pthread_barrier_wait(&barrier);
    pthread_rwlock_rdlock(&rw);
    if (shared_value != 0 + 1 + 2 + 3) phase_ok = 0;
    pthread_rwlock_unlock(&rw);
    return NULL;
}

// ---- Signals to threads.
static volatile sig_atomic_t handled_tid, spinning = 1;
static void on_signal(int sig) {
    (void)sig;
    handled_tid = gettid_();
    spinning = 0;
}
static void *spinner(void *arg) {
    (void)arg;
    worker_tid = gettid_();
    while (spinning) sched_yield();
    return NULL;
}

// ---- exit from a thread ends the process.
static void *exiter(void *arg) {
    (void)arg;
    exit(3);
}

static void *sleeper(void *arg) {
    (void)arg;
    struct timespec ts = {0, 20000000};
    nanosleep(&ts, NULL);
    return NULL;
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    pthread_t t[50];
    void *ret;

    pthread_create(&t[0], NULL, ids, (void *)21);
    pthread_join(t[0], &ret);
    printf("join value %ld, same pid %d, own tid %d\n", (long)ret, worker_pid == getpid(),
           worker_tid != getpid() && worker_tid != 0);
    printf("main tid is pid: %d\n", gettid_() == getpid());

    long total = 0;
    for (int i = 0; i < 4; i++) pthread_create(&t[i], NULL, sum_range, (void *)(long)(1000 * (i + 1)));
    for (int i = 0; i < 4; i++) {
        pthread_join(t[i], &ret);
        total += (long)ret;
    }
    printf("four sums: %ld\n", total);

    for (int i = 0; i < 4; i++) pthread_create(&t[i], NULL, increment, NULL);
    for (int i = 0; i < 4; i++) pthread_join(t[i], NULL);
    printf("mutex counter %ld, atomic counter %ld\n", counter, atomic_counter);

    pthread_create(&t[0], NULL, producer, NULL);
    long consumed = 0;
    for (int i = 0; i < 200; i++) {
        pthread_mutex_lock(&lock);
        while (q_len == 0) pthread_cond_wait(&not_empty, &lock);
        consumed += queue[q_head];
        q_head = (q_head + 1) % QSIZE;
        q_len--;
        pthread_cond_signal(&not_full);
        pthread_mutex_unlock(&lock);
    }
    pthread_join(t[0], NULL);
    printf("queue sum %ld\n", consumed);

    long tls_sum = 0;
    for (int i = 0; i < 3; i++) pthread_create(&t[i], NULL, tls_worker, (void *)(long)(i + 1));
    for (int i = 0; i < 3; i++) {
        pthread_join(t[i], &ret);
        tls_sum += (long)ret;
    }
    printf("tls: threads %ld, main %d, once ran %d time(s)\n", tls_sum, tls_value, once_runs);

    sem_init(&sem, 0, 0);
    pthread_attr_t detached;
    pthread_attr_init(&detached);
    pthread_attr_setdetachstate(&detached, PTHREAD_CREATE_DETACHED);
    for (int i = 0; i < 3; i++) pthread_create(&t[i], &detached, poster, NULL);
    for (int i = 0; i < 3; i++) sem_wait(&sem);
    printf("semaphore: got 3 posts from detached threads\n");

    pthread_barrier_init(&barrier, NULL, 4);
    for (int i = 0; i < 3; i++) pthread_create(&t[i], NULL, barrier_worker, (void *)(long)(i + 1));
    barrier_worker((void *)0);
    for (int i = 0; i < 3; i++) pthread_join(t[i], NULL);
    printf("barrier and rwlock: %s\n", phase_ok ? "ok" : "broken");

    pthread_mutex_lock(&lock);
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_nsec += 30000000;
    if (deadline.tv_nsec >= 1000000000) {
        deadline.tv_sec++;
        deadline.tv_nsec -= 1000000000;
    }
    int r = pthread_cond_timedwait(&not_empty, &lock, &deadline);
    pthread_mutex_unlock(&lock);
    printf("timed wait: %s\n", r == ETIMEDOUT ? "ETIMEDOUT" : strerror(r));

    for (int i = 0; i < 50; i++) pthread_create(&t[i], NULL, sum_range, (void *)(long)i);
    total = 0;
    for (int i = 0; i < 50; i++) {
        pthread_join(t[i], &ret);
        total += (long)ret;
    }
    printf("fifty threads: %ld\n", total);

    // pthread_kill reaches the chosen thread.
    signal(SIGUSR1, on_signal);
    worker_tid = 0;
    pthread_create(&t[0], NULL, spinner, NULL);
    while (__atomic_load_n(&worker_tid, __ATOMIC_SEQ_CST) == 0) sched_yield();
    pthread_kill(t[0], SIGUSR1);
    pthread_join(t[0], NULL);
    printf("pthread_kill handled in the target: %d\n", handled_tid == worker_tid);

    // A process signal goes to a thread that does not block it.
    sigset_t usr2, old;
    sigemptyset(&usr2);
    sigaddset(&usr2, SIGUSR2);
    signal(SIGUSR2, on_signal);
    spinning = 1;
    worker_tid = 0;
    handled_tid = 0;
    pthread_create(&t[0], NULL, spinner, NULL);
    while (__atomic_load_n(&worker_tid, __ATOMIC_SEQ_CST) == 0) sched_yield();
    pthread_sigmask(SIG_BLOCK, &usr2, &old);
    kill(getpid(), SIGUSR2);
    pthread_join(t[0], NULL);
    printf("process signal blocked in main: handled %s\n",
           handled_tid == worker_tid ? "by the worker" : handled_tid == gettid_() ? "by main" : "nowhere");
    pthread_sigmask(SIG_SETMASK, &old, NULL);

    // exit() in a thread ends the whole process.
    pid_t pid = fork();
    if (pid == 0) {
        pthread_create(&t[0], NULL, exiter, NULL);
        pthread_join(t[0], NULL);
        _exit(99);
    }
    int status;
    waitpid(pid, &status, 0);
    printf("exit in a thread: status %d\n", WEXITSTATUS(status));

    // fork in a threaded process: the child has only the calling thread.
    pthread_create(&t[0], NULL, sleeper, NULL);
    pid = fork();
    if (pid == 0) _exit(7);
    waitpid(pid, &status, 0);
    pthread_join(t[0], NULL);
    printf("fork with threads: child status %d\n", WEXITSTATUS(status));

    // The main thread leaves first; the process ends with the last one.
    pid = fork();
    if (pid == 0) {
        pthread_create(&t[0], NULL, sleeper, NULL);
        pthread_exit(NULL);
    }
    waitpid(pid, &status, 0);
    printf("main thread exits first: status %d\n", WEXITSTATUS(status));
    return 0;
}
