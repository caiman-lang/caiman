#!/usr/bin/env python3
"""Platform boundary check (DECISIONS 103.11, lane 025): the runtime reaches the operating system and the CPU only
through rt_os (runtime/os/). This script fails when runtime/**/*.{h,c} (outside runtime/os/ and runtime/tests/) or a
string literal of prototype/src/cgen.rs or prototype/src/cgen_mir.rs (outside #[cfg(test)] items) names a platform
header, a platform call, a platform constant, a platform type or a platform macro. Comments are ignored. Explicit
exceptions live in tools/platform_exceptions.txt, one per line:
  <file> | <token> | <removal note>
A line with an empty removal note is itself an error. Exit 0 = clean, 1 = violations, 2 = bad exceptions file.
  tools/check_platform.py [--root DIR]      check the tree at DIR (default: this repo)
"""
import os, re, sys

# Calls are matched as `name(` not preceded by an identifier character, so rt_os_read( and rt_tcp_read( are not hits.
CALLS = """socket bind listen accept accept4 connect setsockopt getsockopt getsockname send recv sendfile sendto recvfrom
read write pread pwrite readv writev open close fcntl ioctl pipe pipe2 dup dup2 fsync fdatasync ftruncate fstat stat lstat
rename unlink mkdir rmdir lseek mmap munmap mprotect madvise poll ppoll select epoll_create epoll_create1 epoll_ctl
epoll_wait kqueue kevent kevent64 signal sigaction sigprocmask sigaltstack setitimer getitimer timer_create clock_gettime
clock_gettime_nsec_np clock_getres gettimeofday nanosleep usleep sleep sched_yield sched_setaffinity pthread_create pthread_join
pthread_mutex_lock fork execve execvp waitpid kill getpid gettid syscall _exit isatty getrusage backtrace __cpuid __get_cpuid
__builtin_cpu_init __builtin_cpu_supports __builtin_ia32_crc32di epoll_pwait epoll_pwait2 eventfd sendfile64
io_uring_setup io_uring_enter io_uring_register flock opendir readdir closedir getpeername inet_pton htonl htons ntohl ntohs
CreateFileA CreateFileW WSAStartup closesocket CreateIoCompletionPort GetQueuedCompletionStatus GetQueuedCompletionStatusEx
PostQueuedCompletionStatus CancelIoEx CancelIo WSASocketA WSASocketW WSARecv WSASend WSAIoctl WSAGetLastError WSACleanup
AcceptEx ConnectEx TransmitFile ReadFile WriteFile FlushFileBuffers MoveFileExW ReplaceFileW LockFileEx UnlockFileEx
DeleteFileW CreateDirectoryW FindFirstFileW FindNextFileW FindClose GetFileAttributesExW SetFilePointerEx SetEndOfFile
CloseHandle QueryPerformanceCounter QueryPerformanceFrequency GetSystemTimePreciseAsFileTime SetConsoleCtrlHandler
ConvertThreadToFiber CreateFiberEx SwitchToFiber
""".split()
CONSTS = r"""EPOLL\w+ SOCK_STREAM SOCK_NONBLOCK SOCK_CLOEXEC AF_INET AF_INET6 SOL_SOCKET SO_\w+ IPPROTO_\w+ TCP_NODELAY MSG_\w+
O_RDONLY O_WRONLY O_RDWR O_CREAT O_TRUNC O_APPEND O_CLOEXEC O_NONBLOCK O_ACCMODE F_GETFL F_SETFL F_SETFD FD_CLOEXEC
SIGPIPE SIGTERM SIGUSR1 SIGUSR2 SIGPROF SIGALRM SIGINT SIGSEGV SIGKILL SIG_IGN SIG_DFL ITIMER_\w+ CLOCK_MONOTONIC CLOCK_REALTIME
EINTR EAGAIN EWOULDBLOCK EINPROGRESS EINVAL ENOSYS EOPNOTSUPP ENOENT EBADF EPIPE ECONNRESET POLLIN POLLOUT POLLERR POLLHUP
INADDR_\w+
DIR EVFILT_\w+ EV_\w+ NOTE_\w+ F_FULLFSYNC F_BARRIERFSYNC CLOCK_UPTIME_RAW IORING_\w+ IOSQE_\w+ EFD_\w+
HANDLE SOCKET OVERLAPPED WSAOVERLAPPED LPWSAOVERLAPPED WSABUF DWORD ULONG_PTR LARGE_INTEGER
INVALID_HANDLE_VALUE INVALID_SOCKET FILE_FLAG_OVERLAPPED WSA_IO_PENDING ERROR_IO_PENDING""".split()
INCLUDES = re.compile(r'#\s*include\s*<(?:sys/[\w/.]+|linux/[\w/.]+|unistd\.h|fcntl\.h|poll\.h|signal\.h|time\.h|errno\.h|netinet/[\w.]+|arpa/[\w.]+|netdb\.h|pthread\.h|'
                      r'nmmintrin\.h|immintrin\.h|x86intrin\.h|emmintrin\.h|arm_neon\.h|arm_acle\.h|cpuid\.h|windows\.h|winsock2\.h|ws2tcpip\.h|mswsock\.h|io\.h|direct\.h|synchapi\.h|fibersapi\.h|dirent\.h|sched\.h|semaphore\.h|ucontext\.h|execinfo\.h)>')
CALL_RE = re.compile(r'(?<![A-Za-z0-9_])(' + '|'.join(re.escape(c) for c in CALLS) + r')\s*\(')
CONST_RE = re.compile(r'(?<![A-Za-z0-9_])(' + '|'.join(CONSTS) + r')(?![A-Za-z0-9_])')
TYPE_RE = re.compile(r'(?<![A-Za-z0-9_])(ssize_t|off_t|pid_t|socklen_t|suseconds_t|sigset_t|pthread_t|pthread_mutex_t|__m128i|__m256i|__m512i|struct\s+(?:stat|pollfd|sockaddr\w*|epoll_event|kevent\w*|io_uring\w*|timespec|timeval|itimerval|sigaction))(?![A-Za-z0-9_])')
MACROS = re.compile(r'(?<![A-Za-z0-9_])(_GNU_SOURCE|_POSIX_C_SOURCE|_DARWIN_C_SOURCE|_WIN32|_WIN64|WIN32_LEAN_AND_MEAN|_WIN32_WINNT|__linux__|__APPLE__|__MACH__|__MINGW32__|__MINGW64__|__x86_64__|__aarch64__|__SSE4_2__|__ARM_FEATURE_CRC32)(?![A-Za-z0-9_])')

def strip_c_comments(text):
    """Replaces comments with blanks of the same line structure; string and char literals are kept as they are."""
    out, i, n = [], 0, len(text)
    while i < n:
        c = text[i]
        if c == '/' and i + 1 < n and text[i + 1] == '*':
            j = text.find('*/', i + 2)
            j = n if j < 0 else j + 2
            out.append(''.join('\n' if ch == '\n' else ' ' for ch in text[i:j]))
            i = j
        elif c == '/' and i + 1 < n and text[i + 1] == '/':
            j = text.find('\n', i)
            j = n if j < 0 else j
            out.append(' ' * (j - i))
            i = j
        elif c in '"\'':
            j = i + 1
            while j < n and text[j] != c:
                j += 2 if text[j] == '\\' else 1
            out.append(text[i:j + 1])
            i = j + 1
        else:
            out.append(c)
            i += 1
    return ''.join(out)

def _lex_rust_tokens(text):
    """Token-aware Rust lexer handling comments (including nested /* */), raw/byte/c strings, char literals, and lifetimes."""
    tokens = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if c in ' \t\r\n':
            i += 1
            continue
        if c == '/' and i + 1 < n and text[i + 1] == '/':
            j = text.find('\n', i + 2)
            i = n if j < 0 else j
            continue
        if c == '/' and i + 1 < n and text[i + 1] == '*':
            depth = 1
            i += 2
            while i < n and depth > 0:
                if text[i:i + 2] == '/*':
                    depth += 1
                    i += 2
                elif text[i:i + 2] == '*/':
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue
        raw_pfx = 2 if text[i:i + 2] in ('br', 'cr') else (1 if c == 'r' else 0)
        if raw_pfx:
            j = i + raw_pfx
            while j < n and text[j] == '#':
                j += 1
            if j < n and text[j] == '"':
                hashes = j - (i + raw_pfx)
                k = j + 1
                close = '"' + '#' * hashes
                while k < n:
                    if text[k] == '"' and text[k:k + 1 + hashes] == close:
                        k += 1 + hashes
                        break
                    k += 1
                tokens.append(('RAW_STR', text[i:k], i, k))
                i = k
                continue
        if text[i:i + 2] == 'r#' and i + 2 < n and (text[i + 2].isalpha() or text[i + 2] == '_'):
            j = i + 2
            while j < n and (text[j].isalnum() or text[j] == '_'):
                j += 1
            tokens.append(('IDENT', text[i:j], i, j))
            i = j
            continue
        str_pfx = 1 if (c in ('b', 'c') and i + 1 < n and text[i + 1] == '"') else (0 if c == '"' else -1)
        if str_pfx >= 0:
            k = i + str_pfx + 1
            while k < n:
                ch = text[k]
                if ch == '\\':
                    k += 2 if k + 1 < n else 1
                elif ch == '"':
                    k += 1
                    break
                else:
                    k += 1
            tokens.append(('STR', text[i:k], i, k))
            i = k
            continue
        if text[i:i + 2] == "b'":
            k = i + 2
            if k < n and text[k] == '\\':
                k += 2
                while k < n and text[k] != "'" and text[k] != '\n':
                    k += 2 if text[k] == '\\' else 1
                if k < n and text[k] == "'":
                    k += 1
            elif k + 1 < n and text[k + 1] == "'":
                k += 2
            tokens.append(('CHAR', text[i:k], i, k))
            i = k
            continue
        if c == "'":
            k = i + 1
            if k < n and text[k] == '\\':
                k += 2
                while k < n and text[k] != "'" and text[k] != '\n':
                    k += 2 if text[k] == '\\' else 1
                if k < n and text[k] == "'":
                    k += 1
                tokens.append(('CHAR', text[i:k], i, k))
                i = k
                continue
            elif k + 1 < n and text[k] != "'" and text[k] != '\n' and text[k + 1] == "'":
                tokens.append(('CHAR', text[i:k + 2], i, k + 2))
                i = k + 2
                continue
            else:
                j = k
                while j < n and (text[j].isalnum() or text[j] == '_'):
                    j += 1
                tokens.append(('LIFETIME', text[i:j], i, j))
                i = j
                continue
        if c.isalpha() or c == '_':
            j = i + 1
            while j < n and (text[j].isalnum() or text[j] == '_'):
                j += 1
            tokens.append(('IDENT', text[i:j], i, j))
            i = j
            continue
        if c.isdigit():
            j = i + 1
            while j < n and (text[j].isalnum() or text[j] == '_'):
                j += 1
            tokens.append(('NUM', text[i:j], i, j))
            i = j
            continue
        tokens.append(('PUNCT', c, i, i + 1))
        i += 1
    return tokens

def strip_cfg_test_rust(text):
    """Blanks out #[cfg(test)] items while preserving exact line structure."""
    tokens = _lex_rust_tokens(text)
    blank_spans = []
    ti, n = 0, len(tokens)
    while ti < n:
        kind, val, start_pos, _ = tokens[ti]
        if kind == 'PUNCT' and val == '#' and ti + 1 < n and tokens[ti + 1][0] == 'PUNCT' and tokens[ti + 1][1] == '[':
            bd, k = 1, ti + 2
            while k < n and bd > 0:
                if tokens[k][0] == 'PUNCT':
                    if tokens[k][1] == '[':
                        bd += 1
                    elif tokens[k][1] == ']':
                        bd -= 1
                k += 1
            if [t[1] for t in tokens[ti + 2:k - 1]] == ['cfg', '(', 'test', ')']:
                ti = k
                while ti + 1 < n and tokens[ti][0] == 'PUNCT' and tokens[ti][1] == '#' and tokens[ti + 1][0] == 'PUNCT' and tokens[ti + 1][1] == '[':
                    bd, ti = 1, ti + 2
                    while ti < n and bd > 0:
                        if tokens[ti][0] == 'PUNCT':
                            if tokens[ti][1] == '[':
                                bd += 1
                            elif tokens[ti][1] == ']':
                                bd -= 1
                        ti += 1
                bd = pd = kd = 0
                is_semi = saw_kw = saw_const = False
                end_pos = start_pos
                while ti < n:
                    tk, tv, _, t_end = tokens[ti]
                    end_pos = t_end
                    if bd == 0 and pd == 0 and kd == 0:
                        if tk == 'IDENT':
                            if tv in ('fn', 'mod', 'struct', 'enum', 'union', 'trait', 'impl', 'macro_rules'):
                                saw_kw = True
                            elif tv in ('use', 'type', 'static') and not saw_kw:
                                is_semi = True
                                saw_kw = True
                            elif tv == 'const' and not saw_kw:
                                saw_const = True
                        elif tk == 'PUNCT' and tv in (':', '=') and saw_const and not saw_kw:
                            is_semi = True
                            saw_kw = True
                    if tk == 'PUNCT':
                        if tv == '(':
                            pd += 1
                        elif tv == ')':
                            pd = max(0, pd - 1)
                        elif tv == '[':
                            kd += 1
                        elif tv == ']':
                            kd = max(0, kd - 1)
                        elif tv == '{':
                            bd += 1
                        elif tv == '}':
                            bd -= 1
                            if bd <= 0 and pd == 0 and kd == 0 and not is_semi:
                                ti += 1
                                break
                        elif tv == ';' and bd == 0 and pd == 0 and kd == 0:
                            ti += 1
                            break
                    ti += 1
                blank_spans.append((start_pos, end_pos))
                continue
        ti += 1
    if not blank_spans:
        return text
    out, pos = [], 0
    for s, e in blank_spans:
        out.append(text[pos:s])
        out.append(''.join('\n' if ch == '\n' else ' ' for ch in text[s:e]))
        pos = e
    out.append(text[pos:])
    return ''.join(out)

def rust_literals(text):
    """Lines of a Rust file (outside #[cfg(test)] items) reduced to their single-line string-literal contents."""
    stripped = strip_cfg_test_rust(text)
    res = []
    for ln, line in enumerate(stripped.split('\n'), 1):
        s = line.strip()
        if s.startswith('//'):
            continue
        for m in re.finditer(r'"((?:[^"\\]|\\.)*)"', line):
            lit = re.sub(r'\\([\\"\'nrt0])', lambda mm: {'\\': '\\', '"': '"', "'": "'", 'n': ' ', 'r': ' ', 't': ' ', '0': ' '}[mm.group(1)], m.group(1))
            res.append((ln, lit))
    return res

def scan(label, text, line_offset_texts=None):
    hits = []
    for ln, line in enumerate(text.split('\n'), 1):
        for rx in (INCLUDES, CALL_RE, CONST_RE, TYPE_RE, MACROS):
            for m in rx.finditer(line):
                tok = m.group(1) if rx.groups else m.group(0)
                hits.append((label, ln, tok, line.strip()[:100]))
    return hits

def load_exceptions(root):
    path = os.path.join(root, 'tools', 'platform_exceptions.txt')
    ex, bad = set(), []
    if os.path.exists(path):
        with open(path, encoding='utf-8') as f:
            for k, raw in enumerate(f, 1):
                line = raw.strip()
                if not line or line.startswith('#'):
                    continue
                parts = [p.strip() for p in line.split('|')]
                if len(parts) != 3 or not all(parts):
                    bad.append(f'tools/platform_exceptions.txt:{k}: need "<file> | <token> | <removal note>"')
                else:
                    ex.add((parts[0], parts[1]))
    return ex, bad

def check(root):
    ex, bad = load_exceptions(root)
    if bad:
        return None, bad
    hits = []
    rt = os.path.join(root, 'runtime')
    rt_abs = os.path.abspath(rt)
    if os.path.isdir(rt):
        for dirpath, dn, fn in os.walk(rt):
            if os.path.abspath(dirpath) == rt_abs:
                dn[:] = sorted(d for d in dn if d not in ('os', 'tests'))
            else:
                dn[:] = sorted(dn)
            for name in sorted(fn):
                if name.endswith('.h') or name.endswith('.c'):
                    full = os.path.join(dirpath, name)
                    rel = os.path.relpath(full, root).replace(os.sep, '/')
                    with open(full, encoding='utf-8') as f:
                        hits += scan(rel, strip_c_comments(f.read()))
    for rel in ('prototype/src/cgen.rs', 'prototype/src/cgen_mir.rs'):
        p = os.path.join(root, rel)
        if os.path.exists(p):
            with open(p, encoding='utf-8') as f:
                for ln, lit in rust_literals(f.read()):
                    for h in scan(rel, lit):
                        hits.append((h[0], ln, h[2], h[3]))
    return [h for h in hits if (h[0], h[2]) not in ex], []

def main(argv):
    root = os.path.abspath(os.path.join(os.path.dirname(__file__), '..'))
    if '--root' in argv:
        root = os.path.abspath(argv[argv.index('--root') + 1])
    hits, bad = check(root)
    if bad:
        print('\n'.join(bad))
        return 2
    for f, ln, tok, line in hits:
        print(f'{f}:{ln}: platform name outside runtime/os/: {tok}   [{line}]')
    print(f'platform boundary: {len(hits)} violation(s)')
    return 1 if hits else 0

if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
