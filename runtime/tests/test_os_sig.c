/* Area os: the signal installer (rt_os_install_sig) on the three rt_os implementations. It installs one handler for one signal
   with SA_RESTART and with SIGTERM and SIGUSR1 blocked while the handler runs; a later install of the same signal replaces the
   handler, and another signal's disposition is left alone. The tests read the installed disposition back with sigaction(2),
   raise the signal, and record inside the handler which signal arrived and which signals were blocked. */
#include "harness.h"
#include <signal.h>

static volatile sig_atomic_t hits = 0;
static volatile sig_atomic_t last_sig = 0;
static volatile sig_atomic_t term_blocked_in_handler = 0;
static volatile sig_atomic_t usr1_blocked_in_handler = 0;

static void handler_a(int sig) {
    sigset_t cur;
    hits++;
    last_sig = sig;
    term_blocked_in_handler = 0;
    usr1_blocked_in_handler = 0;
    if (sigprocmask(SIG_SETMASK, NULL, &cur) == 0) {
        term_blocked_in_handler = sigismember(&cur, SIGTERM) ? 1 : 0;
        usr1_blocked_in_handler = sigismember(&cur, SIGUSR1) ? 1 : 0;
    }
}

static void handler_b(int sig) {
    (void)sig;
    hits += 100;
}

static int blocked_now(int sig) {
    sigset_t cur;
    if (sigprocmask(SIG_SETMASK, NULL, &cur) != 0) return -1;
    return sigismember(&cur, sig) ? 1 : 0;
}

static void the_installed_handler_runs_and_sees_the_signals_the_installer_blocks(void) {
    struct sigaction old;
    memset(&old, 0, sizeof old);
    hits = 0;
    last_sig = 0;
    CHECK(sigaction(SIGUSR1, NULL, &old) == 0);
    CHECK(old.sa_handler == SIG_DFL); /* nothing installed before */
    rt_os_install_sig(SIGUSR1, handler_a);
    memset(&old, 0, sizeof old);
    CHECK(sigaction(SIGUSR1, NULL, &old) == 0);
    CHECK(old.sa_handler == handler_a);
    CHECK((old.sa_flags & SA_RESTART) != 0);
    CHECK(sigismember(&old.sa_mask, SIGTERM) == 1);
    CHECK(sigismember(&old.sa_mask, SIGUSR1) == 1);
    CHECK_EQ(blocked_now(SIGUSR1), 0); /* the install does not block the signal in the calling thread */
    CHECK_EQ(blocked_now(SIGTERM), 0);
    CHECK(raise(SIGUSR1) == 0);
    CHECK_EQ(hits, 1);
    CHECK_EQ(last_sig, SIGUSR1);
    CHECK_EQ(term_blocked_in_handler, 1); /* SIGTERM and SIGUSR1 are blocked while the handler runs */
    CHECK_EQ(usr1_blocked_in_handler, 1);
    CHECK_EQ(blocked_now(SIGUSR1), 0); /* and the mask is the caller's again afterwards */
    CHECK_EQ(blocked_now(SIGTERM), 0);
    CHECK(raise(SIGUSR1) == 0);
    CHECK_EQ(hits, 2); /* the handler stays installed */
}

static void a_second_install_of_one_signal_replaces_its_handler(void) {
    struct sigaction old;
    hits = 0;
    rt_os_install_sig(SIGUSR1, handler_b);
    memset(&old, 0, sizeof old);
    CHECK(sigaction(SIGUSR1, NULL, &old) == 0);
    CHECK(old.sa_handler == handler_b);
    CHECK(raise(SIGUSR1) == 0);
    CHECK_EQ(hits, 100); /* the new handler ran, and the old one did not */
}

static void each_signal_keeps_its_own_handler(void) {
    struct sigaction old;
    hits = 0;
    last_sig = 0;
    rt_os_install_sig(SIGUSR1, handler_a);
    memset(&old, 0, sizeof old);
    CHECK(sigaction(SIGUSR2, NULL, &old) == 0);
    CHECK(old.sa_handler == SIG_DFL); /* installing SIGUSR1 left SIGUSR2 alone */
    rt_os_install_sig(SIGUSR2, handler_a);
    CHECK(raise(SIGUSR2) == 0);
    CHECK_EQ(hits, 1);
    CHECK_EQ(last_sig, SIGUSR2);
    CHECK(raise(SIGUSR1) == 0);
    CHECK_EQ(hits, 2);
    CHECK_EQ(last_sig, SIGUSR1);
    /* SIGTERM gets its handler too; it is not raised here (the installer is what is under test, and a wrong install would end
       the process), so the check reads the disposition back. */
    rt_os_install_sig(SIGTERM, handler_a);
    memset(&old, 0, sizeof old);
    CHECK(sigaction(SIGTERM, NULL, &old) == 0);
    CHECK(old.sa_handler == handler_a);
    CHECK((old.sa_flags & SA_RESTART) != 0);
}

int main(void) {
    t_init();
    RUN(the_installed_handler_runs_and_sees_the_signals_the_installer_blocks);
    RUN(a_second_install_of_one_signal_replaces_its_handler);
    RUN(each_signal_keeps_its_own_handler);
    signal(SIGUSR1, SIG_DFL);
    signal(SIGUSR2, SIG_DFL);
    signal(SIGTERM, SIG_DFL);
    T_DONE();
}
