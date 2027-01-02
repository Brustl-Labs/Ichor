#if defined(__linux__) && !defined(_GNU_SOURCE)
#define _GNU_SOURCE
#endif

#include "ichor_eco_rt.h"

#include <errno.h>
#include <limits.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#ifdef _MSC_VER
#pragma comment(lib, "ws2_32.lib")
#endif
#else
#include <arpa/inet.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <pthread.h>
#include <stdatomic.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>
#endif

static inline int64_t ichor_sat_add_i64(int64_t a, int64_t b) {
    if (b > 0 && a > INT64_MAX - b) return INT64_MAX;
    if (b < 0 && a < INT64_MIN - b) return INT64_MIN;
    return a + b;
}

static inline int64_t ichor_sat_sub_i64(int64_t a, int64_t b) {
    if (b < 0 && a > INT64_MAX + b) return INT64_MAX;
    if (b > 0 && a < INT64_MIN + b) return INT64_MIN;
    return a - b;
}

static inline int64_t ichor_sat_mul_i64(int64_t a, int64_t b) {
    if (a == 0 || b == 0) return 0;
    if (a > 0) {
        if (b > 0) {
            if (a > INT64_MAX / b) return INT64_MAX;
        } else {
            if (b < INT64_MIN / a) return INT64_MIN;
        }
    } else {
        if (b > 0) {
            if (a < INT64_MIN / b) return INT64_MIN;
        } else {
            if (a < INT64_MAX / b) return INT64_MAX;
        }
    }
    return a * b;
}

static inline uint64_t ichor_abs_diff_i64(int64_t a, int64_t b) {
    return (a >= b) ? ((uint64_t)a - (uint64_t)b) : ((uint64_t)b - (uint64_t)a);
}

/* ============================================================================
 * 1. Byte/Text Output Helper (eco_io_*)
 * ============================================================================ */

int64_t ichor_eco_io_write_stdout(uint64_t ptr, int64_t len) {
    if (ptr == 0 || len <= 0) return 0;
    size_t written = fwrite((const void*)(uintptr_t)ptr, 1, (size_t)len, stdout);
    fflush(stdout);
    return (int64_t)written;
}

/* ============================================================================
 * 2. Hardened Dual-Stack IPv4/IPv6 + DNS TCP Socket Bridge (eco_tcp_*)
 *    POSIX: getaddrinfo, AF_INET/AF_INET6, SOCK_CLOEXEC/FD_CLOEXEC,
 *           EINTR retry loops, SO_NOSIGPIPE (macOS/BSD) & MSG_NOSIGNAL (Linux)
 *    Win32: Winsock2 (WSAStartup, closesocket, SO_RCVTIMEO/SO_SNDTIMEO)
 * ============================================================================ */

#ifdef _WIN32
static INIT_ONCE ichor_eco_wsa_once = INIT_ONCE_STATIC_INIT;
static int ichor_eco_wsa_init_rc = 0;

static BOOL CALLBACK ichor_eco_wsa_init_cb(PINIT_ONCE once, PVOID param, PVOID* ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    WSADATA wsa;
    int rc = WSAStartup(MAKEWORD(2, 2), &wsa);
    ichor_eco_wsa_init_rc = (rc != 0) ? -rc : 0;
    return TRUE;
}

static int ichor_eco_tcp_init(void) {
    if (!InitOnceExecuteOnce(&ichor_eco_wsa_once, ichor_eco_wsa_init_cb, NULL, NULL)) {
        return -1;
    }
    return ichor_eco_wsa_init_rc;
}

static int64_t ichor_eco_tcp_last_err(void) {
    int e = WSAGetLastError();
    return e > 0 ? -(int64_t)e : -1;
}

static void ichor_eco_tcp_close_raw(int64_t fd) {
    if (fd >= 0) closesocket((SOCKET)fd);
}

static void ichor_eco_tcp_configure_fd(int64_t fd, int nodelay) {
    if (nodelay) {
        int one = 1;
        setsockopt((SOCKET)fd, IPPROTO_TCP, TCP_NODELAY, (const char*)&one, sizeof(one));
    }
}
#else
static int ichor_eco_tcp_init(void) {
    return 0;
}

static int64_t ichor_eco_tcp_last_err(void) {
    int e = errno;
    return e > 0 ? -(int64_t)e : -1;
}

static void ichor_eco_tcp_close_raw(int64_t fd) {
    if (fd >= 0) close((int)fd);
}

static void ichor_eco_tcp_set_cloexec(int fd) {
#ifndef SOCK_CLOEXEC
    int flags = fcntl(fd, F_GETFD);
    if (flags >= 0) {
        (void)fcntl(fd, F_SETFD, flags | FD_CLOEXEC);
    }
#else
    (void)fd;
#endif
}

static void ichor_eco_tcp_configure_fd(int64_t fd, int nodelay) {
    int sfd = (int)fd;
    if (nodelay) {
        int one = 1;
        setsockopt(sfd, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
    }
#ifdef SO_NOSIGPIPE
    {
        int one = 1;
        setsockopt(sfd, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof(one));
    }
#endif
}
#endif

static int ichor_eco_tcp_copy_host(uint64_t host_ptr, int64_t host_len, char* out, size_t out_cap) {
    if (host_ptr == 0 || host_len <= 0) {
        out[0] = '\0';
        return 0;
    }
    if ((size_t)host_len >= out_cap) return -1;
    const char* src = (const char*)(uintptr_t)host_ptr;
    for (int64_t i = 0; i < host_len; i++) {
        if (src[i] == '\0') return -1;
        out[i] = src[i];
    }
    out[host_len] = '\0';
    return 1;
}

int64_t ichor_eco_tcp_listen(uint64_t host_ptr, int64_t host_len, int64_t port) {
    if (port < 0 || port > 65535) return -EINVAL;
    int init_rc = ichor_eco_tcp_init();
    if (init_rc < 0) return init_rc;

    char host_buf[256];
    int has_host = ichor_eco_tcp_copy_host(host_ptr, host_len, host_buf, sizeof(host_buf));
    if (has_host < 0) return -EINVAL;

    char port_buf[16];
    snprintf(port_buf, sizeof(port_buf), "%lld", (long long)port);

    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_flags = AI_PASSIVE;

    struct addrinfo* res = NULL;
    int gai_rc = getaddrinfo(has_host ? host_buf : NULL, port_buf, &hints, &res);
    if (gai_rc != 0 || res == NULL) {
        return -EINVAL;
    }

    int64_t last_err = -EINVAL;
    for (struct addrinfo* rp = res; rp != NULL; rp = rp->ai_next) {
#ifdef _WIN32
        SOCKET s = socket(rp->ai_family, rp->ai_socktype, rp->ai_protocol);
        if (s == INVALID_SOCKET) {
            last_err = ichor_eco_tcp_last_err();
            continue;
        }
        int64_t fd = (int64_t)s;
        int opt = 1;
        setsockopt(s, SOL_SOCKET, SO_REUSEADDR, (const char*)&opt, sizeof(opt));
        if (rp->ai_family == AF_INET6 && (!has_host || strcmp(host_buf, "::") == 0)) {
            int v6only = 0;
            setsockopt(s, IPPROTO_IPV6, IPV6_V6ONLY, (const char*)&v6only, sizeof(v6only));
        }
        if (bind(s, rp->ai_addr, (int)rp->ai_addrlen) == SOCKET_ERROR) {
            last_err = ichor_eco_tcp_last_err();
            ichor_eco_tcp_close_raw(fd);
            continue;
        }
        if (listen(s, 128) == SOCKET_ERROR) {
            last_err = ichor_eco_tcp_last_err();
            ichor_eco_tcp_close_raw(fd);
            continue;
        }
        freeaddrinfo(res);
        return fd;
#else
        int stype = rp->ai_socktype;
#ifdef SOCK_CLOEXEC
        stype |= SOCK_CLOEXEC;
#endif
        int fd = socket(rp->ai_family, stype, rp->ai_protocol);
        if (fd < 0) {
            last_err = ichor_eco_tcp_last_err();
            continue;
        }
        ichor_eco_tcp_set_cloexec(fd);
        int opt = 1;
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &opt, sizeof(opt));
        if (rp->ai_family == AF_INET6 && (!has_host || strcmp(host_buf, "::") == 0)) {
            int v6only = 0;
            setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &v6only, sizeof(v6only));
        }
        ichor_eco_tcp_configure_fd((int64_t)fd, 0);
        if (bind(fd, rp->ai_addr, rp->ai_addrlen) < 0) {
            last_err = ichor_eco_tcp_last_err();
            ichor_eco_tcp_close_raw((int64_t)fd);
            continue;
        }
        if (listen(fd, 128) < 0) {
            last_err = ichor_eco_tcp_last_err();
            ichor_eco_tcp_close_raw((int64_t)fd);
            continue;
        }
        freeaddrinfo(res);
        return (int64_t)fd;
#endif
    }

    freeaddrinfo(res);
    return last_err;
}

int64_t ichor_eco_tcp_connect(uint64_t host_ptr, int64_t host_len, int64_t port) {
    if (port <= 0 || port > 65535) return -EINVAL;
    int init_rc = ichor_eco_tcp_init();
    if (init_rc < 0) return init_rc;

    char host_buf[256];
    int has_host = ichor_eco_tcp_copy_host(host_ptr, host_len, host_buf, sizeof(host_buf));
    if (has_host <= 0) return -EINVAL;

    char port_buf[16];
    snprintf(port_buf, sizeof(port_buf), "%lld", (long long)port);

    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;

    struct addrinfo* res = NULL;
    int gai_rc = getaddrinfo(host_buf, port_buf, &hints, &res);
    if (gai_rc != 0 || res == NULL) {
        return -EINVAL;
    }

    int64_t last_err = -EINVAL;
    for (struct addrinfo* rp = res; rp != NULL; rp = rp->ai_next) {
#ifdef _WIN32
        SOCKET s = socket(rp->ai_family, rp->ai_socktype, rp->ai_protocol);
        if (s == INVALID_SOCKET) {
            last_err = ichor_eco_tcp_last_err();
            continue;
        }
        int64_t fd = (int64_t)s;
        ichor_eco_tcp_configure_fd(fd, 1);
        if (connect(s, rp->ai_addr, (int)rp->ai_addrlen) == SOCKET_ERROR) {
            last_err = ichor_eco_tcp_last_err();
            ichor_eco_tcp_close_raw(fd);
            continue;
        }
        freeaddrinfo(res);
        return fd;
#else
        int stype = rp->ai_socktype;
#ifdef SOCK_CLOEXEC
        stype |= SOCK_CLOEXEC;
#endif
        int fd = socket(rp->ai_family, stype, rp->ai_protocol);
        if (fd < 0) {
            last_err = ichor_eco_tcp_last_err();
            continue;
        }
        ichor_eco_tcp_set_cloexec(fd);
        ichor_eco_tcp_configure_fd((int64_t)fd, 1);
        int rc;
        do {
            rc = connect(fd, rp->ai_addr, rp->ai_addrlen);
        } while (rc < 0 && errno == EINTR);
        if (rc < 0 && errno != EISCONN) {
            last_err = ichor_eco_tcp_last_err();
            ichor_eco_tcp_close_raw((int64_t)fd);
            continue;
        }
        freeaddrinfo(res);
        return (int64_t)fd;
#endif
    }

    freeaddrinfo(res);
    return last_err;
}

static int64_t ichor_eco_monotonic_ms(void) {
#ifdef _WIN32
    return (int64_t)GetTickCount64();
#else
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0) {
        return 0;
    }
    return (int64_t)ts.tv_sec * 1000 + (int64_t)(ts.tv_nsec / 1000000);
#endif
}

int64_t ichor_eco_tcp_connect_timeout_ms(uint64_t host_ptr, int64_t host_len, int64_t port, int64_t timeout_ms) {
    if (port <= 0 || port > 65535) return -EINVAL;
    if (timeout_ms < 0) return -EINVAL;
    if (timeout_ms == 0) {
        return ichor_eco_tcp_connect(host_ptr, host_len, port);
    }

    int init_rc = ichor_eco_tcp_init();
    if (init_rc < 0) return init_rc;

    char host_buf[256];
    int has_host = ichor_eco_tcp_copy_host(host_ptr, host_len, host_buf, sizeof(host_buf));
    if (has_host <= 0) return -EINVAL;

    char port_buf[16];
    snprintf(port_buf, sizeof(port_buf), "%lld", (long long)port);

    int64_t deadline_ms = ichor_sat_add_i64(ichor_eco_monotonic_ms(), timeout_ms);

    struct addrinfo hints;
    memset(&hints, 0, sizeof(hints));
    hints.ai_family = AF_UNSPEC;
    hints.ai_socktype = SOCK_STREAM;

    struct addrinfo* res = NULL;
    int gai_rc = getaddrinfo(host_buf, port_buf, &hints, &res);
    if (gai_rc != 0 || res == NULL) {
        return -EINVAL;
    }

    int64_t last_err = -EINVAL;
    for (struct addrinfo* rp = res; rp != NULL; rp = rp->ai_next) {
        int64_t rem_ms = deadline_ms - ichor_eco_monotonic_ms();
        if (rem_ms <= 0) {
#ifdef _WIN32
            last_err = -(int64_t)WSAETIMEDOUT;
#else
            last_err = -ETIMEDOUT;
#endif
            break;
        }
#ifdef _WIN32
        SOCKET s = socket(rp->ai_family, rp->ai_socktype, rp->ai_protocol);
        if (s == INVALID_SOCKET) {
            last_err = ichor_eco_tcp_last_err();
            continue;
        }
        int64_t fd = (int64_t)s;
        ichor_eco_tcp_configure_fd(fd, 1);

        u_long nb = 1;
        if (ioctlsocket(s, FIONBIO, &nb) == SOCKET_ERROR) {
            last_err = ichor_eco_tcp_last_err();
            ichor_eco_tcp_close_raw(fd);
            continue;
        }

        int rc = connect(s, rp->ai_addr, (int)rp->ai_addrlen);
        if (rc == SOCKET_ERROR) {
            int werr = WSAGetLastError();
            if (werr != WSAEWOULDBLOCK && werr != WSAEINPROGRESS) {
                last_err = werr > 0 ? -(int64_t)werr : -1;
                ichor_eco_tcp_close_raw(fd);
                continue;
            }
            fd_set wfds, efds;
            FD_ZERO(&wfds);
            FD_ZERO(&efds);
            FD_SET(s, &wfds);
            FD_SET(s, &efds);
            struct timeval tv;
            tv.tv_sec = (long)(rem_ms / 1000);
            tv.tv_usec = (long)((rem_ms % 1000) * 1000);
            int sel = select(0, NULL, &wfds, &efds, &tv);
            if (sel == 0) {
                last_err = -(int64_t)WSAETIMEDOUT;
                ichor_eco_tcp_close_raw(fd);
                continue;
            }
            if (sel == SOCKET_ERROR) {
                last_err = ichor_eco_tcp_last_err();
                ichor_eco_tcp_close_raw(fd);
                continue;
            }
            int so_err = 0;
            int so_len = (int)sizeof(so_err);
            if (getsockopt(s, SOL_SOCKET, SO_ERROR, (char*)&so_err, &so_len) == SOCKET_ERROR) {
                last_err = ichor_eco_tcp_last_err();
                ichor_eco_tcp_close_raw(fd);
                continue;
            }
            if (so_err != 0) {
                last_err = -(int64_t)so_err;
                ichor_eco_tcp_close_raw(fd);
                continue;
            }
        }
        nb = 0;
        (void)ioctlsocket(s, FIONBIO, &nb);
        freeaddrinfo(res);
        return fd;
#else
        int stype = rp->ai_socktype;
#ifdef SOCK_CLOEXEC
        stype |= SOCK_CLOEXEC;
#endif
        int fd = socket(rp->ai_family, stype, rp->ai_protocol);
        if (fd < 0) {
            last_err = ichor_eco_tcp_last_err();
            continue;
        }
        ichor_eco_tcp_set_cloexec(fd);
        ichor_eco_tcp_configure_fd((int64_t)fd, 1);

        int orig_flags = fcntl(fd, F_GETFL, 0);
        if (orig_flags < 0 || fcntl(fd, F_SETFL, orig_flags | O_NONBLOCK) < 0) {
            last_err = ichor_eco_tcp_last_err();
            ichor_eco_tcp_close_raw((int64_t)fd);
            continue;
        }

        int rc;
        do {
            rc = connect(fd, rp->ai_addr, rp->ai_addrlen);
        } while (rc < 0 && errno == EINTR);

        if (rc < 0 && errno != EISCONN) {
            if (errno != EINPROGRESS) {
                last_err = ichor_eco_tcp_last_err();
                ichor_eco_tcp_close_raw((int64_t)fd);
                continue;
            }
            int connected = 0;
            while (1) {
                int64_t wait_ms = deadline_ms - ichor_eco_monotonic_ms();
                if (wait_ms <= 0) {
                    last_err = -ETIMEDOUT;
                    break;
                }
                int poll_ms = wait_ms > 2147483647 ? 2147483647 : (int)wait_ms;
                struct pollfd pfd;
                pfd.fd = fd;
                pfd.events = POLLOUT;
                pfd.revents = 0;
                int prc = poll(&pfd, 1, poll_ms);
                if (prc < 0) {
                    if (errno == EINTR) continue;
                    last_err = ichor_eco_tcp_last_err();
                    break;
                }
                if (prc == 0) {
                    last_err = -ETIMEDOUT;
                    break;
                }
                int so_err = 0;
                socklen_t so_len = (socklen_t)sizeof(so_err);
                if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &so_err, &so_len) < 0) {
                    last_err = ichor_eco_tcp_last_err();
                    break;
                }
                if (so_err != 0) {
                    last_err = -(int64_t)so_err;
                    break;
                }
                connected = 1;
                break;
            }
            if (!connected) {
                ichor_eco_tcp_close_raw((int64_t)fd);
                continue;
            }
        }

        if (fcntl(fd, F_SETFL, orig_flags & ~O_NONBLOCK) < 0) {
            last_err = ichor_eco_tcp_last_err();
            ichor_eco_tcp_close_raw((int64_t)fd);
            continue;
        }
        freeaddrinfo(res);
        return (int64_t)fd;
#endif
    }

    freeaddrinfo(res);
    return last_err;
}

int64_t ichor_eco_tcp_listen_loopback(int64_t port) {
    static const char lo[] = "127.0.0.1";
    return ichor_eco_tcp_listen((uint64_t)(uintptr_t)lo, 9, port > 0 ? port : 0);
}

int64_t ichor_eco_tcp_local_port(int64_t fd) {
    if (fd < 0) return -EBADF;
    struct sockaddr_storage addr;
    memset(&addr, 0, sizeof(addr));
    socklen_t len = (socklen_t)sizeof(addr);
#ifdef _WIN32
    if (getsockname((SOCKET)fd, (struct sockaddr*)&addr, &len) == SOCKET_ERROR) {
        return ichor_eco_tcp_last_err();
    }
#else
    if (getsockname((int)fd, (struct sockaddr*)&addr, &len) < 0) {
        return ichor_eco_tcp_last_err();
    }
#endif
    if (addr.ss_family == AF_INET) {
        return (int64_t)ntohs(((const struct sockaddr_in*)&addr)->sin_port);
    }
    if (addr.ss_family == AF_INET6) {
        return (int64_t)ntohs(((const struct sockaddr_in6*)&addr)->sin6_port);
    }
    return -EINVAL;
}

int64_t ichor_eco_tcp_accept(int64_t listen_fd) {
    if (listen_fd < 0) return -EBADF;
    struct sockaddr_storage peer;
    socklen_t len = (socklen_t)sizeof(peer);
#ifdef _WIN32
    SOCKET cfd = accept((SOCKET)listen_fd, (struct sockaddr*)&peer, &len);
    if (cfd == INVALID_SOCKET) return ichor_eco_tcp_last_err();
    ichor_eco_tcp_configure_fd((int64_t)cfd, 1);
    return (int64_t)cfd;
#else
    int cfd;
    do {
#if defined(__linux__) && defined(SOCK_CLOEXEC)
        cfd = accept4((int)listen_fd, (struct sockaddr*)&peer, &len, SOCK_CLOEXEC);
#else
        cfd = accept((int)listen_fd, (struct sockaddr*)&peer, &len);
#endif
    } while (cfd < 0 && errno == EINTR);
    if (cfd < 0) return ichor_eco_tcp_last_err();
#if !(defined(__linux__) && defined(SOCK_CLOEXEC))
    {
        int flags = fcntl(cfd, F_GETFD);
        if (flags >= 0) {
            (void)fcntl(cfd, F_SETFD, flags | FD_CLOEXEC);
        }
    }
#endif
    ichor_eco_tcp_configure_fd((int64_t)cfd, 1);
    return (int64_t)cfd;
#endif
}

int64_t ichor_eco_tcp_connect_loopback(int64_t port) {
    static const char lo[] = "127.0.0.1";
    return ichor_eco_tcp_connect((uint64_t)(uintptr_t)lo, 9, port);
}

int64_t ichor_eco_tcp_send(int64_t fd, uint64_t ptr, int64_t len) {
    if (fd < 0) return -EBADF;
    if (ptr == 0 || len <= 0) return 0;
#ifdef _WIN32
    int n = send((SOCKET)fd, (const char*)(uintptr_t)ptr, (int)len, 0);
    if (n == SOCKET_ERROR) return ichor_eco_tcp_last_err();
    return (int64_t)n;
#else
    ssize_t n;
    do {
#ifdef MSG_NOSIGNAL
        n = send((int)fd, (const void*)(uintptr_t)ptr, (size_t)len, MSG_NOSIGNAL);
#else
        n = send((int)fd, (const void*)(uintptr_t)ptr, (size_t)len, 0);
#endif
    } while (n < 0 && errno == EINTR);
    if (n < 0) return ichor_eco_tcp_last_err();
    return (int64_t)n;
#endif
}

int64_t ichor_eco_tcp_recv(int64_t fd, uint64_t ptr, int64_t len) {
    if (fd < 0) return -EBADF;
    if (ptr == 0 || len <= 0) return 0;
#ifdef _WIN32
    int n = recv((SOCKET)fd, (char*)(uintptr_t)ptr, (int)len, 0);
    if (n == SOCKET_ERROR) return ichor_eco_tcp_last_err();
    return (int64_t)n;
#else
    ssize_t n;
    do {
        n = recv((int)fd, (void*)(uintptr_t)ptr, (size_t)len, 0);
    } while (n < 0 && errno == EINTR);
    if (n < 0) return ichor_eco_tcp_last_err();
    return (int64_t)n;
#endif
}

int64_t ichor_eco_tcp_set_timeout_ms(int64_t fd, int64_t ms) {
    if (fd < 0) return -EBADF;
    if (ms < 0) return -EINVAL;
#ifdef _WIN32
    DWORD tv = (DWORD)ms;
    if (setsockopt((SOCKET)fd, SOL_SOCKET, SO_RCVTIMEO, (const char*)&tv, sizeof(tv)) == SOCKET_ERROR) {
        return ichor_eco_tcp_last_err();
    }
    if (setsockopt((SOCKET)fd, SOL_SOCKET, SO_SNDTIMEO, (const char*)&tv, sizeof(tv)) == SOCKET_ERROR) {
        return ichor_eco_tcp_last_err();
    }
    return 0;
#else
    struct timeval tv;
    tv.tv_sec = ms / 1000;
    tv.tv_usec = (ms % 1000) * 1000;
    if (setsockopt((int)fd, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv)) < 0) return ichor_eco_tcp_last_err();
    if (setsockopt((int)fd, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv)) < 0) return ichor_eco_tcp_last_err();
    return 0;
#endif
}

int64_t ichor_eco_tcp_close(int64_t fd) {
    if (fd < 0) return -EBADF;
#ifdef _WIN32
    if (closesocket((SOCKET)fd) == SOCKET_ERROR) return ichor_eco_tcp_last_err();
    return 0;
#else
    if (close((int)fd) < 0) return ichor_eco_tcp_last_err();
    return 0;
#endif
}

/* ============================================================================
 * 3. SQLite3 Dynamic C ABI Bridge (eco_sqlite_*)
 *    Loads libsqlite3 via dlopen (POSIX) or LoadLibraryA (Win32) at runtime so
 *    no hard -lsqlite3 link flag is required while executing real SQLite3.
 * ============================================================================ */

typedef struct ichor_sqlite3 ichor_sqlite3;
typedef struct ichor_sqlite3_stmt ichor_sqlite3_stmt;

typedef int (*ichor_sq_open_fn)(const char*, ichor_sqlite3**);
typedef int (*ichor_sq_open_v2_fn)(const char*, ichor_sqlite3**, int, const char*);
typedef int (*ichor_sq_close_fn)(ichor_sqlite3*);
typedef int (*ichor_sq_exec_fn)(ichor_sqlite3*, const char*, void*, void*, char**);
typedef void (*ichor_sq_free_fn)(void*);
typedef int (*ichor_sq_prepare_v2_fn)(ichor_sqlite3*, const char*, int, ichor_sqlite3_stmt**, const char**);
typedef int (*ichor_sq_bind_int64_fn)(ichor_sqlite3_stmt*, int, int64_t);
typedef int (*ichor_sq_bind_double_fn)(ichor_sqlite3_stmt*, int, double);
typedef int (*ichor_sq_bind_text_fn)(ichor_sqlite3_stmt*, int, const char*, int, void(*)(void*));
typedef int (*ichor_sq_bind_blob_fn)(ichor_sqlite3_stmt*, int, const void*, int, void(*)(void*));
typedef int (*ichor_sq_bind_null_fn)(ichor_sqlite3_stmt*, int);
typedef int (*ichor_sq_step_fn)(ichor_sqlite3_stmt*);
typedef int (*ichor_sq_reset_fn)(ichor_sqlite3_stmt*);
typedef int (*ichor_sq_clear_bindings_fn)(ichor_sqlite3_stmt*);
typedef int (*ichor_sq_finalize_fn)(ichor_sqlite3_stmt*);
typedef int (*ichor_sq_col_count_fn)(ichor_sqlite3_stmt*);
typedef int (*ichor_sq_col_type_fn)(ichor_sqlite3_stmt*, int);
typedef int64_t (*ichor_sq_col_int64_fn)(ichor_sqlite3_stmt*, int);
typedef double (*ichor_sq_col_double_fn)(ichor_sqlite3_stmt*, int);
typedef int (*ichor_sq_col_bytes_fn)(ichor_sqlite3_stmt*, int);
typedef const unsigned char* (*ichor_sq_col_text_fn)(ichor_sqlite3_stmt*, int);
typedef const void* (*ichor_sq_col_blob_fn)(ichor_sqlite3_stmt*, int);
typedef int (*ichor_sq_changes_fn)(ichor_sqlite3*);
typedef int64_t (*ichor_sq_last_insert_rowid_fn)(ichor_sqlite3*);
typedef int (*ichor_sq_errcode_fn)(ichor_sqlite3*);
typedef const char* (*ichor_sq_errmsg_fn)(ichor_sqlite3*);
typedef int (*ichor_sq_busy_timeout_fn)(ichor_sqlite3*, int);

typedef struct {
    int initialized;
    int available;
    void* lib;
    ichor_sq_open_fn open;
    ichor_sq_open_v2_fn open_v2;
    ichor_sq_close_fn close_v2;
    ichor_sq_exec_fn exec;
    ichor_sq_free_fn sq_free;
    ichor_sq_prepare_v2_fn prepare_v2;
    ichor_sq_bind_int64_fn bind_int64;
    ichor_sq_bind_double_fn bind_double;
    ichor_sq_bind_text_fn bind_text;
    ichor_sq_bind_blob_fn bind_blob;
    ichor_sq_bind_null_fn bind_null;
    ichor_sq_step_fn step;
    ichor_sq_reset_fn reset;
    ichor_sq_clear_bindings_fn clear_bindings;
    ichor_sq_finalize_fn finalize;
    ichor_sq_col_count_fn col_count;
    ichor_sq_col_type_fn col_type;
    ichor_sq_col_int64_fn col_int64;
    ichor_sq_col_double_fn col_double;
    ichor_sq_col_bytes_fn col_bytes;
    ichor_sq_col_text_fn col_text;
    ichor_sq_col_blob_fn col_blob;
    ichor_sq_changes_fn changes;
    ichor_sq_last_insert_rowid_fn last_insert_rowid;
    ichor_sq_errcode_fn errcode;
    ichor_sq_errmsg_fn errmsg;
    ichor_sq_busy_timeout_fn busy_timeout;
} ichor_sqlite_api_t;

static ichor_sqlite_api_t ichor_sq_api = {0};

#ifdef _WIN32
static void* ichor_eco_dl_open(const char* name) {
    return (void*)LoadLibraryA(name);
}

static void* ichor_eco_dl_sym(void* handle, const char* sym) {
    FARPROC proc = GetProcAddress((HMODULE)handle, sym);
    void* ptr = NULL;
    memcpy(&ptr, &proc, sizeof(ptr));
    return ptr;
}
#else
static void* ichor_eco_dl_open(const char* name) {
    return dlopen(name, RTLD_LAZY | RTLD_LOCAL);
}

static void* ichor_eco_dl_sym(void* handle, const char* sym) {
    return dlsym(handle, sym);
}
#endif

static void ichor_sqlite_load_once(void) {
#ifdef _WIN32
    const char* candidates[] = {
        "sqlite3.dll",
        "libsqlite3-0.dll",
        "winsqlite3.dll",
        NULL
    };
#else
    const char* candidates[] = {
        "libsqlite3.so.0",
        "libsqlite3.so",
        "libsqlite3.dylib",
        "/usr/lib/libsqlite3.dylib",
        "/opt/homebrew/opt/sqlite/lib/libsqlite3.dylib",
        "/usr/local/opt/sqlite/lib/libsqlite3.dylib",
        NULL
    };
#endif
    void* h = NULL;
    for (int i = 0; candidates[i] != NULL; i++) {
        h = ichor_eco_dl_open(candidates[i]);
        if (h != NULL) break;
    }
    if (h == NULL) {
        ichor_sq_api.available = 0;
        ichor_sq_api.initialized = 1;
        return;
    }
    ichor_sq_api.lib = h;
    ichor_sq_api.open = (ichor_sq_open_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_open");
    ichor_sq_api.open_v2 = (ichor_sq_open_v2_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_open_v2");
    ichor_sq_api.close_v2 = (ichor_sq_close_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_close_v2");
    if (!ichor_sq_api.close_v2) {
        ichor_sq_api.close_v2 = (ichor_sq_close_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_close");
    }
    ichor_sq_api.exec = (ichor_sq_exec_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_exec");
    ichor_sq_api.sq_free = (ichor_sq_free_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_free");
    ichor_sq_api.prepare_v2 = (ichor_sq_prepare_v2_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_prepare_v2");
    ichor_sq_api.bind_int64 = (ichor_sq_bind_int64_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_bind_int64");
    ichor_sq_api.bind_double = (ichor_sq_bind_double_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_bind_double");
    ichor_sq_api.bind_text = (ichor_sq_bind_text_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_bind_text");
    ichor_sq_api.bind_blob = (ichor_sq_bind_blob_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_bind_blob");
    ichor_sq_api.bind_null = (ichor_sq_bind_null_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_bind_null");
    ichor_sq_api.step = (ichor_sq_step_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_step");
    ichor_sq_api.reset = (ichor_sq_reset_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_reset");
    ichor_sq_api.clear_bindings = (ichor_sq_clear_bindings_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_clear_bindings");
    ichor_sq_api.finalize = (ichor_sq_finalize_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_finalize");
    ichor_sq_api.col_count = (ichor_sq_col_count_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_column_count");
    ichor_sq_api.col_type = (ichor_sq_col_type_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_column_type");
    ichor_sq_api.col_int64 = (ichor_sq_col_int64_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_column_int64");
    ichor_sq_api.col_double = (ichor_sq_col_double_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_column_double");
    ichor_sq_api.col_bytes = (ichor_sq_col_bytes_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_column_bytes");
    ichor_sq_api.col_text = (ichor_sq_col_text_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_column_text");
    ichor_sq_api.col_blob = (ichor_sq_col_blob_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_column_blob");
    ichor_sq_api.changes = (ichor_sq_changes_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_changes");
    ichor_sq_api.last_insert_rowid = (ichor_sq_last_insert_rowid_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_last_insert_rowid");
    ichor_sq_api.errcode = (ichor_sq_errcode_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_errcode");
    ichor_sq_api.errmsg = (ichor_sq_errmsg_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_errmsg");
    ichor_sq_api.busy_timeout = (ichor_sq_busy_timeout_fn)(uintptr_t)ichor_eco_dl_sym(h, "sqlite3_busy_timeout");

    ichor_sq_api.available = (
        ichor_sq_api.open &&
        ichor_sq_api.open_v2 &&
        ichor_sq_api.close_v2 &&
        ichor_sq_api.exec &&
        ichor_sq_api.sq_free &&
        ichor_sq_api.prepare_v2 &&
        ichor_sq_api.bind_int64 &&
        ichor_sq_api.bind_double &&
        ichor_sq_api.bind_text &&
        ichor_sq_api.bind_blob &&
        ichor_sq_api.bind_null &&
        ichor_sq_api.step &&
        ichor_sq_api.reset &&
        ichor_sq_api.clear_bindings &&
        ichor_sq_api.finalize &&
        ichor_sq_api.col_count &&
        ichor_sq_api.col_type &&
        ichor_sq_api.col_int64 &&
        ichor_sq_api.col_double &&
        ichor_sq_api.col_bytes &&
        ichor_sq_api.col_text &&
        ichor_sq_api.col_blob &&
        ichor_sq_api.changes &&
        ichor_sq_api.last_insert_rowid &&
        ichor_sq_api.errcode &&
        ichor_sq_api.errmsg &&
        ichor_sq_api.busy_timeout
    ) ? 1 : 0;
    ichor_sq_api.initialized = 1;
}

#ifdef _WIN32
static INIT_ONCE ichor_sq_once = INIT_ONCE_STATIC_INIT;
static BOOL CALLBACK ichor_sqlite_init_cb(PINIT_ONCE once, PVOID param, PVOID* ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    ichor_sqlite_load_once();
    return TRUE;
}
#else
static pthread_once_t ichor_sq_once = PTHREAD_ONCE_INIT;
#endif

static int ichor_sqlite_ensure_loaded(void) {
#ifdef _WIN32
    (void)InitOnceExecuteOnce(&ichor_sq_once, ichor_sqlite_init_cb, NULL, NULL);
#else
    (void)pthread_once(&ichor_sq_once, ichor_sqlite_load_once);
#endif
    return ichor_sq_api.available;
}

/* Generational opaque handle tables for SQLite connections and statements */
#define ICHOR_SQ_HANDLE_STMT_TAG 0x80000000u
#define ICHOR_SQ_HANDLE_IDX_MASK 0x7FFFFFFFu

typedef struct {
    ichor_sqlite3* db;
    uint32_t gen;
    uint32_t active_ops;
    int in_use;
    int closing;
} ichor_sq_conn_slot_t;

typedef struct {
    ichor_sqlite3_stmt* stmt;
    uint64_t conn_handle;
    uint32_t conn_idx;
    uint32_t gen;
    uint32_t active_ops;
    int in_use;
    int closing;
} ichor_sq_stmt_slot_t;

#ifdef _WIN32
static SRWLOCK ichor_sq_table_lock = SRWLOCK_INIT;
static inline void ichor_sq_lock(void) { AcquireSRWLockExclusive(&ichor_sq_table_lock); }
static inline void ichor_sq_unlock(void) { ReleaseSRWLockExclusive(&ichor_sq_table_lock); }
#else
static pthread_mutex_t ichor_sq_table_lock = PTHREAD_MUTEX_INITIALIZER;
static inline void ichor_sq_lock(void) { (void)pthread_mutex_lock(&ichor_sq_table_lock); }
static inline void ichor_sq_unlock(void) { (void)pthread_mutex_unlock(&ichor_sq_table_lock); }
#endif

static ichor_sq_conn_slot_t* ichor_sq_conns = NULL;
static uint32_t ichor_sq_conn_cap = 0;

static ichor_sq_stmt_slot_t* ichor_sq_stmts = NULL;
static uint32_t ichor_sq_stmt_cap = 0;

static inline uint32_t ichor_sq_next_gen(uint32_t gen) {
    gen++;
    if (gen == 0u) gen = 1u;
    return gen;
}

static inline uint64_t ichor_sq_make_conn_handle(uint32_t idx, uint32_t gen) {
    return ((uint64_t)gen << 32) | (uint64_t)(idx + 1u);
}

static inline uint64_t ichor_sq_make_stmt_handle(uint32_t idx, uint32_t gen) {
    return ((uint64_t)gen << 32) | (uint64_t)((idx + 1u) | ICHOR_SQ_HANDLE_STMT_TAG);
}

static uint64_t ichor_sq_conn_register(ichor_sqlite3* db) {
    if (!db) return 0;
    ichor_sq_lock();
    for (uint32_t i = 0; i < ichor_sq_conn_cap; i++) {
        if (!ichor_sq_conns[i].in_use && ichor_sq_conns[i].active_ops == 0u) {
            if (ichor_sq_conns[i].gen == 0u) ichor_sq_conns[i].gen = 1u;
            ichor_sq_conns[i].db = db;
            ichor_sq_conns[i].in_use = 1;
            ichor_sq_conns[i].closing = 0;
            uint64_t h = ichor_sq_make_conn_handle(i, ichor_sq_conns[i].gen);
            ichor_sq_unlock();
            return h;
        }
    }
    uint32_t new_cap = (ichor_sq_conn_cap == 0u) ? 16u : (ichor_sq_conn_cap * 2u);
    if (new_cap <= ichor_sq_conn_cap || new_cap >= ICHOR_SQ_HANDLE_IDX_MASK) {
        ichor_sq_unlock();
        return 0;
    }
    ichor_sq_conn_slot_t* grown = (ichor_sq_conn_slot_t*)realloc(
        ichor_sq_conns, (size_t)new_cap * sizeof(ichor_sq_conn_slot_t)
    );
    if (!grown) {
        ichor_sq_unlock();
        return 0;
    }
    memset(grown + ichor_sq_conn_cap, 0, (size_t)(new_cap - ichor_sq_conn_cap) * sizeof(ichor_sq_conn_slot_t));
    uint32_t idx = ichor_sq_conn_cap;
    ichor_sq_conns = grown;
    ichor_sq_conn_cap = new_cap;
    ichor_sq_conns[idx].gen = 1u;
    ichor_sq_conns[idx].db = db;
    ichor_sq_conns[idx].active_ops = 0u;
    ichor_sq_conns[idx].in_use = 1;
    ichor_sq_conns[idx].closing = 0;
    uint64_t h = ichor_sq_make_conn_handle(idx, ichor_sq_conns[idx].gen);
    ichor_sq_unlock();
    return h;
}

static int ichor_sq_conn_acquire(uint64_t handle, uint32_t* out_idx, ichor_sqlite3** out_db) {
    if (handle == 0u) return 0;
    uint32_t low = (uint32_t)(handle & 0xFFFFFFFFu);
    if ((low & ICHOR_SQ_HANDLE_STMT_TAG) != 0u) return 0;
    uint32_t raw_idx = low & ICHOR_SQ_HANDLE_IDX_MASK;
    uint32_t gen = (uint32_t)(handle >> 32);
    if (raw_idx == 0u || gen == 0u) return 0;
    uint32_t idx = raw_idx - 1u;

    ichor_sq_lock();
    if (idx < ichor_sq_conn_cap &&
        ichor_sq_conns[idx].in_use &&
        !ichor_sq_conns[idx].closing &&
        ichor_sq_conns[idx].gen == gen &&
        ichor_sq_conns[idx].db != NULL) {
        ichor_sq_conns[idx].active_ops++;
        *out_idx = idx;
        *out_db = ichor_sq_conns[idx].db;
        ichor_sq_unlock();
        return 1;
    }
    ichor_sq_unlock();
    return 0;
}

static void ichor_sq_conn_release(uint32_t conn_idx) {
    ichor_sqlite3* db_to_close = NULL;
    ichor_sq_lock();
    if (conn_idx < ichor_sq_conn_cap) {
        ichor_sq_conn_slot_t* slot = &ichor_sq_conns[conn_idx];
        if (slot->active_ops > 0u) slot->active_ops--;
        if (slot->closing && slot->active_ops == 0u && slot->in_use) {
            db_to_close = slot->db;
            slot->db = NULL;
            slot->in_use = 0;
            slot->closing = 0;
            slot->gen = ichor_sq_next_gen(slot->gen);
        }
    }
    ichor_sq_unlock();
    if (db_to_close) {
        (void)ichor_sq_api.close_v2(db_to_close);
    }
}

static uint64_t ichor_sq_stmt_register_for_conn(
    uint32_t conn_idx,
    uint64_t conn_handle,
    ichor_sqlite3_stmt* stmt
) {
    if (!stmt) return 0;
    ichor_sq_lock();
    if (conn_idx >= ichor_sq_conn_cap ||
        !ichor_sq_conns[conn_idx].in_use ||
        ichor_sq_conns[conn_idx].closing ||
        ichor_sq_make_conn_handle(conn_idx, ichor_sq_conns[conn_idx].gen) != conn_handle) {
        ichor_sq_unlock();
        return 0;
    }
    for (uint32_t i = 0; i < ichor_sq_stmt_cap; i++) {
        if (!ichor_sq_stmts[i].in_use && ichor_sq_stmts[i].active_ops == 0u) {
            if (ichor_sq_stmts[i].gen == 0u) ichor_sq_stmts[i].gen = 1u;
            ichor_sq_stmts[i].stmt = stmt;
            ichor_sq_stmts[i].conn_handle = conn_handle;
            ichor_sq_stmts[i].conn_idx = conn_idx;
            ichor_sq_stmts[i].in_use = 1;
            ichor_sq_stmts[i].closing = 0;
            uint64_t h = ichor_sq_make_stmt_handle(i, ichor_sq_stmts[i].gen);
            ichor_sq_unlock();
            return h;
        }
    }
    uint32_t new_cap = (ichor_sq_stmt_cap == 0u) ? 32u : (ichor_sq_stmt_cap * 2u);
    if (new_cap <= ichor_sq_stmt_cap || new_cap >= ICHOR_SQ_HANDLE_IDX_MASK) {
        ichor_sq_unlock();
        return 0;
    }
    ichor_sq_stmt_slot_t* grown = (ichor_sq_stmt_slot_t*)realloc(
        ichor_sq_stmts, (size_t)new_cap * sizeof(ichor_sq_stmt_slot_t)
    );
    if (!grown) {
        ichor_sq_unlock();
        return 0;
    }
    memset(grown + ichor_sq_stmt_cap, 0, (size_t)(new_cap - ichor_sq_stmt_cap) * sizeof(ichor_sq_stmt_slot_t));
    uint32_t idx = ichor_sq_stmt_cap;
    ichor_sq_stmts = grown;
    ichor_sq_stmt_cap = new_cap;
    ichor_sq_stmts[idx].gen = 1u;
    ichor_sq_stmts[idx].stmt = stmt;
    ichor_sq_stmts[idx].conn_handle = conn_handle;
    ichor_sq_stmts[idx].conn_idx = conn_idx;
    ichor_sq_stmts[idx].active_ops = 0u;
    ichor_sq_stmts[idx].in_use = 1;
    ichor_sq_stmts[idx].closing = 0;
    uint64_t h = ichor_sq_make_stmt_handle(idx, ichor_sq_stmts[idx].gen);
    ichor_sq_unlock();
    return h;
}

static int ichor_sq_stmt_acquire(
    uint64_t handle,
    uint32_t* out_stmt_idx,
    uint32_t* out_conn_idx,
    ichor_sqlite3_stmt** out_stmt
) {
    if (handle == 0u) return 0;
    uint32_t low = (uint32_t)(handle & 0xFFFFFFFFu);
    if ((low & ICHOR_SQ_HANDLE_STMT_TAG) == 0u) return 0;
    uint32_t raw_idx = low & ICHOR_SQ_HANDLE_IDX_MASK;
    uint32_t gen = (uint32_t)(handle >> 32);
    if (raw_idx == 0u || gen == 0u) return 0;
    uint32_t idx = raw_idx - 1u;

    ichor_sq_lock();
    if (idx < ichor_sq_stmt_cap &&
        ichor_sq_stmts[idx].in_use &&
        !ichor_sq_stmts[idx].closing &&
        ichor_sq_stmts[idx].gen == gen &&
        ichor_sq_stmts[idx].stmt != NULL) {
        uint32_t cidx = ichor_sq_stmts[idx].conn_idx;
        if (cidx < ichor_sq_conn_cap &&
            ichor_sq_conns[cidx].in_use &&
            !ichor_sq_conns[cidx].closing &&
            ichor_sq_make_conn_handle(cidx, ichor_sq_conns[cidx].gen) == ichor_sq_stmts[idx].conn_handle) {
            ichor_sq_stmts[idx].active_ops++;
            ichor_sq_conns[cidx].active_ops++;
            *out_stmt_idx = idx;
            *out_conn_idx = cidx;
            *out_stmt = ichor_sq_stmts[idx].stmt;
            ichor_sq_unlock();
            return 1;
        }
    }
    ichor_sq_unlock();
    return 0;
}

static void ichor_sq_stmt_release(uint32_t stmt_idx, uint32_t conn_idx) {
    ichor_sqlite3_stmt* stmt_to_finalize = NULL;
    ichor_sqlite3* db_to_close = NULL;
    ichor_sq_lock();
    if (stmt_idx < ichor_sq_stmt_cap) {
        ichor_sq_stmt_slot_t* s = &ichor_sq_stmts[stmt_idx];
        if (s->active_ops > 0u) s->active_ops--;
        if (s->closing && s->active_ops == 0u && s->in_use) {
            stmt_to_finalize = s->stmt;
            s->stmt = NULL;
            s->conn_handle = 0u;
            s->conn_idx = 0u;
            s->in_use = 0;
            s->closing = 0;
            s->gen = ichor_sq_next_gen(s->gen);
        }
    }
    if (conn_idx < ichor_sq_conn_cap) {
        ichor_sq_conn_slot_t* c = &ichor_sq_conns[conn_idx];
        if (c->active_ops > 0u) c->active_ops--;
        if (c->closing && c->active_ops == 0u && c->in_use) {
            db_to_close = c->db;
            c->db = NULL;
            c->in_use = 0;
            c->closing = 0;
            c->gen = ichor_sq_next_gen(c->gen);
        }
    }
    ichor_sq_unlock();
    if (stmt_to_finalize) {
        (void)ichor_sq_api.finalize(stmt_to_finalize);
    }
    if (db_to_close) {
        (void)ichor_sq_api.close_v2(db_to_close);
    }
}

static char* ichor_sq_dup_path(uint64_t path_ptr, int64_t path_len) {
    if (path_ptr == 0u || path_len <= 0 || path_len > INT_MAX || (uint64_t)path_len >= SIZE_MAX) {
        return NULL;
    }
    const void* src = (const void*)(uintptr_t)path_ptr;
    if (memchr(src, '\0', (size_t)path_len) != NULL) {
        return NULL;
    }
    char* path = (char*)malloc((size_t)path_len + 1u);
    if (!path) return NULL;
    memcpy(path, src, (size_t)path_len);
    path[path_len] = '\0';
    return path;
}

bool ichor_eco_sqlite_is_available(void) {
    return ichor_sqlite_ensure_loaded() != 0;
}

uint64_t ichor_eco_sqlite_open(uint64_t path_ptr, int64_t path_len) {
    if (!ichor_sqlite_ensure_loaded()) return 0;
    char* path = ichor_sq_dup_path(path_ptr, path_len);
    if (!path) return 0;
    ichor_sqlite3* db = NULL;
    int rc = ichor_sq_api.open(path, &db);
    free(path);
    if (rc != 0 || db == NULL) {
        if (db) (void)ichor_sq_api.close_v2(db);
        return 0;
    }
    uint64_t h = ichor_sq_conn_register(db);
    if (h == 0u) {
        (void)ichor_sq_api.close_v2(db);
        return 0;
    }
    return h;
}

uint64_t ichor_eco_sqlite_open_v2(uint64_t path_ptr, int64_t path_len, int64_t flags) {
    if (!ichor_sqlite_ensure_loaded()) return 0;
    if (flags <= 0 || flags > INT_MAX) return 0;
    char* path = ichor_sq_dup_path(path_ptr, path_len);
    if (!path) return 0;
    ichor_sqlite3* db = NULL;
    int rc = ichor_sq_api.open_v2(path, &db, (int)flags, NULL);
    free(path);
    if (rc != 0 || db == NULL) {
        if (db) (void)ichor_sq_api.close_v2(db);
        return 0;
    }
    uint64_t h = ichor_sq_conn_register(db);
    if (h == 0u) {
        (void)ichor_sq_api.close_v2(db);
        return 0;
    }
    return h;
}

int64_t ichor_eco_sqlite_close(uint64_t db_handle) {
    if (!ichor_sqlite_ensure_loaded() || db_handle == 0u) return -1;
    uint32_t low = (uint32_t)(db_handle & 0xFFFFFFFFu);
    if ((low & ICHOR_SQ_HANDLE_STMT_TAG) != 0u) return -1;
    uint32_t raw_idx = low & ICHOR_SQ_HANDLE_IDX_MASK;
    uint32_t gen = (uint32_t)(db_handle >> 32);
    if (raw_idx == 0u || gen == 0u) return -1;
    uint32_t idx = raw_idx - 1u;

    ichor_sqlite3_stmt* stack_stmts[64];
    ichor_sqlite3_stmt** to_finalize = stack_stmts;
    size_t fin_count = 0;
    size_t fin_cap = 64;
    ichor_sqlite3* db_to_close = NULL;

    ichor_sq_lock();
    if (idx >= ichor_sq_conn_cap ||
        !ichor_sq_conns[idx].in_use ||
        ichor_sq_conns[idx].closing ||
        ichor_sq_conns[idx].gen != gen) {
        ichor_sq_unlock();
        return -1;
    }
    ichor_sq_conns[idx].closing = 1;

    for (uint32_t i = 0; i < ichor_sq_stmt_cap; i++) {
        ichor_sq_stmt_slot_t* s = &ichor_sq_stmts[i];
        if (s->in_use && s->conn_handle == db_handle) {
            s->closing = 1;
            if (s->active_ops == 0u && s->stmt != NULL) {
                if (fin_count == fin_cap) {
                    size_t next_cap = fin_cap * 2u;
                    ichor_sqlite3_stmt** grown = NULL;
                    if (to_finalize == stack_stmts) {
                        grown = (ichor_sqlite3_stmt**)malloc(next_cap * sizeof(ichor_sqlite3_stmt*));
                        if (grown) memcpy(grown, stack_stmts, fin_count * sizeof(ichor_sqlite3_stmt*));
                    } else {
                        grown = (ichor_sqlite3_stmt**)realloc(to_finalize, next_cap * sizeof(ichor_sqlite3_stmt*));
                    }
                    if (grown) {
                        to_finalize = grown;
                        fin_cap = next_cap;
                    }
                }
                if (fin_count < fin_cap) {
                    to_finalize[fin_count++] = s->stmt;
                    s->stmt = NULL;
                    s->conn_handle = 0u;
                    s->conn_idx = 0u;
                    s->in_use = 0;
                    s->closing = 0;
                    s->gen = ichor_sq_next_gen(s->gen);
                }
            }
        }
    }

    if (ichor_sq_conns[idx].active_ops == 0u) {
        db_to_close = ichor_sq_conns[idx].db;
        ichor_sq_conns[idx].db = NULL;
        ichor_sq_conns[idx].in_use = 0;
        ichor_sq_conns[idx].closing = 0;
        ichor_sq_conns[idx].gen = ichor_sq_next_gen(ichor_sq_conns[idx].gen);
    }
    ichor_sq_unlock();

    for (size_t i = 0; i < fin_count; i++) {
        (void)ichor_sq_api.finalize(to_finalize[i]);
    }
    if (to_finalize != stack_stmts) {
        free(to_finalize);
    }
    if (db_to_close) {
        return (int64_t)ichor_sq_api.close_v2(db_to_close);
    }
    return 0;
}

int64_t ichor_eco_sqlite_exec(uint64_t db_handle, uint64_t sql_ptr, int64_t sql_len) {
    if (!ichor_sqlite_ensure_loaded() || sql_ptr == 0u ||
        sql_len <= 0 || sql_len > INT_MAX || (uint64_t)sql_len >= SIZE_MAX) {
        return -1;
    }
    uint32_t conn_idx = 0;
    ichor_sqlite3* db = NULL;
    if (!ichor_sq_conn_acquire(db_handle, &conn_idx, &db)) return -1;

    char* sql = (char*)malloc((size_t)sql_len + 1u);
    if (!sql) {
        ichor_sq_conn_release(conn_idx);
        return -12;
    }
    memcpy(sql, (const void*)(uintptr_t)sql_ptr, (size_t)sql_len);
    sql[sql_len] = '\0';
    char* errmsg = NULL;
    int rc = ichor_sq_api.exec(db, sql, NULL, NULL, &errmsg);
    if (errmsg) ichor_sq_api.sq_free(errmsg);
    free(sql);
    ichor_sq_conn_release(conn_idx);
    return (int64_t)rc;
}

uint64_t ichor_eco_sqlite_prepare(uint64_t db_handle, uint64_t sql_ptr, int64_t sql_len) {
    if (!ichor_sqlite_ensure_loaded() || sql_ptr == 0u ||
        sql_len <= 0 || sql_len > INT_MAX) {
        return 0;
    }
    uint32_t conn_idx = 0;
    ichor_sqlite3* db = NULL;
    if (!ichor_sq_conn_acquire(db_handle, &conn_idx, &db)) return 0;

    ichor_sqlite3_stmt* stmt = NULL;
    int rc = ichor_sq_api.prepare_v2(
        db,
        (const char*)(uintptr_t)sql_ptr,
        (int)sql_len,
        &stmt,
        NULL
    );
    uint64_t stmt_handle = 0;
    if (rc == 0 && stmt != NULL) {
        stmt_handle = ichor_sq_stmt_register_for_conn(conn_idx, db_handle, stmt);
        if (stmt_handle == 0u) {
            (void)ichor_sq_api.finalize(stmt);
        }
    }
    ichor_sq_conn_release(conn_idx);
    return stmt_handle;
}

int64_t ichor_eco_sqlite_bind_i64(uint64_t stmt_handle, int64_t idx, int64_t val) {
    if (!ichor_sqlite_ensure_loaded() || idx <= 0 || idx > INT_MAX) return -1;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int rc = ichor_sq_api.bind_int64(stmt, (int)idx, val);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_bind_f64(uint64_t stmt_handle, int64_t idx, double val) {
    if (!ichor_sqlite_ensure_loaded() || idx <= 0 || idx > INT_MAX) return -1;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int rc = ichor_sq_api.bind_double(stmt, (int)idx, val);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_bind_text(uint64_t stmt_handle, int64_t idx, uint64_t ptr, int64_t len) {
    if (!ichor_sqlite_ensure_loaded() || idx <= 0 || idx > INT_MAX ||
        len < 0 || len > INT_MAX || (ptr == 0u && len > 0)) {
        return -1;
    }
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    /* SQLITE_TRANSIENT == ((void(*)(void*))-1) so SQLite makes a safe internal copy */
    void (*transient_dtor)(void*) = (void(*)(void*))(intptr_t)-1;
    const char* s = (ptr != 0u && len > 0) ? (const char*)(uintptr_t)ptr : "";
    int rc = ichor_sq_api.bind_text(stmt, (int)idx, s, (int)len, transient_dtor);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_bind_blob(uint64_t stmt_handle, int64_t idx, uint64_t ptr, int64_t len) {
    if (!ichor_sqlite_ensure_loaded() || idx <= 0 || idx > INT_MAX ||
        len < 0 || len > INT_MAX || (ptr == 0u && len > 0)) {
        return -1;
    }
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    void (*transient_dtor)(void*) = (void(*)(void*))(intptr_t)-1;
    const void* b = (ptr != 0u && len > 0) ? (const void*)(uintptr_t)ptr : "";
    int rc = ichor_sq_api.bind_blob(stmt, (int)idx, b, (int)len, transient_dtor);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_bind_null(uint64_t stmt_handle, int64_t idx) {
    if (!ichor_sqlite_ensure_loaded() || idx <= 0 || idx > INT_MAX) return -1;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int rc = ichor_sq_api.bind_null(stmt, (int)idx);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_step(uint64_t stmt_handle) {
    if (!ichor_sqlite_ensure_loaded()) return -1;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int rc = ichor_sq_api.step(stmt);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_reset(uint64_t stmt_handle) {
    if (!ichor_sqlite_ensure_loaded()) return -1;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int rc = ichor_sq_api.reset(stmt);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_clear_bindings(uint64_t stmt_handle) {
    if (!ichor_sqlite_ensure_loaded()) return -1;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int rc = ichor_sq_api.clear_bindings(stmt);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_finalize(uint64_t stmt_handle) {
    if (!ichor_sqlite_ensure_loaded() || stmt_handle == 0u) return -1;
    uint32_t low = (uint32_t)(stmt_handle & 0xFFFFFFFFu);
    if ((low & ICHOR_SQ_HANDLE_STMT_TAG) == 0u) return -1;
    uint32_t raw_idx = low & ICHOR_SQ_HANDLE_IDX_MASK;
    uint32_t gen = (uint32_t)(stmt_handle >> 32);
    if (raw_idx == 0u || gen == 0u) return -1;
    uint32_t idx = raw_idx - 1u;

    ichor_sqlite3_stmt* stmt_to_finalize = NULL;
    ichor_sq_lock();
    if (idx >= ichor_sq_stmt_cap ||
        !ichor_sq_stmts[idx].in_use ||
        ichor_sq_stmts[idx].closing ||
        ichor_sq_stmts[idx].gen != gen) {
        ichor_sq_unlock();
        return -1;
    }
    ichor_sq_stmts[idx].closing = 1;
    if (ichor_sq_stmts[idx].active_ops == 0u) {
        stmt_to_finalize = ichor_sq_stmts[idx].stmt;
        ichor_sq_stmts[idx].stmt = NULL;
        ichor_sq_stmts[idx].conn_handle = 0u;
        ichor_sq_stmts[idx].conn_idx = 0u;
        ichor_sq_stmts[idx].in_use = 0;
        ichor_sq_stmts[idx].closing = 0;
        ichor_sq_stmts[idx].gen = ichor_sq_next_gen(ichor_sq_stmts[idx].gen);
    }
    ichor_sq_unlock();
    if (stmt_to_finalize) {
        return (int64_t)ichor_sq_api.finalize(stmt_to_finalize);
    }
    return 0;
}

int64_t ichor_eco_sqlite_col_count(uint64_t stmt_handle) {
    if (!ichor_sqlite_ensure_loaded()) return -1;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int rc = ichor_sq_api.col_count(stmt);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_col_type(uint64_t stmt_handle, int64_t col) {
    if (!ichor_sqlite_ensure_loaded() || col < 0 || col > INT_MAX) return -1;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int rc = ichor_sq_api.col_type(stmt, (int)col);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_col_i64(uint64_t stmt_handle, int64_t col) {
    if (!ichor_sqlite_ensure_loaded() || col < 0 || col > INT_MAX) return 0;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return 0;
    int64_t val = ichor_sq_api.col_int64(stmt, (int)col);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return val;
}

double ichor_eco_sqlite_col_f64(uint64_t stmt_handle, int64_t col) {
    if (!ichor_sqlite_ensure_loaded() || col < 0 || col > INT_MAX) return 0.0;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return 0.0;
    double val = ichor_sq_api.col_double(stmt, (int)col);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return val;
}

int64_t ichor_eco_sqlite_col_bytes(uint64_t stmt_handle, int64_t col) {
    if (!ichor_sqlite_ensure_loaded() || col < 0 || col > INT_MAX) return -1;
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int rc = ichor_sq_api.col_bytes(stmt, (int)col);
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_col_copy_text(uint64_t stmt_handle, int64_t col, uint64_t dst_ptr, int64_t dst_cap) {
    if (!ichor_sqlite_ensure_loaded() || col < 0 || col > INT_MAX ||
        dst_cap < 0 || dst_cap > INT_MAX || (dst_ptr == 0u && dst_cap > 0)) {
        return -1;
    }
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int64_t copy_n = 0;
    if (dst_cap > 0) {
        const unsigned char* txt = ichor_sq_api.col_text(stmt, (int)col);
        int n = ichor_sq_api.col_bytes(stmt, (int)col);
        if (txt && n > 0) {
            copy_n = (int64_t)n < dst_cap ? (int64_t)n : dst_cap;
            memcpy((void*)(uintptr_t)dst_ptr, txt, (size_t)copy_n);
        }
    }
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return copy_n;
}

int64_t ichor_eco_sqlite_col_copy_blob(uint64_t stmt_handle, int64_t col, uint64_t dst_ptr, int64_t dst_cap) {
    if (!ichor_sqlite_ensure_loaded() || col < 0 || col > INT_MAX ||
        dst_cap < 0 || dst_cap > INT_MAX || (dst_ptr == 0u && dst_cap > 0)) {
        return -1;
    }
    uint32_t stmt_idx = 0, conn_idx = 0;
    ichor_sqlite3_stmt* stmt = NULL;
    if (!ichor_sq_stmt_acquire(stmt_handle, &stmt_idx, &conn_idx, &stmt)) return -1;
    int64_t copy_n = 0;
    if (dst_cap > 0) {
        const void* blob = ichor_sq_api.col_blob(stmt, (int)col);
        int n = ichor_sq_api.col_bytes(stmt, (int)col);
        if (blob && n > 0) {
            copy_n = (int64_t)n < dst_cap ? (int64_t)n : dst_cap;
            memcpy((void*)(uintptr_t)dst_ptr, blob, (size_t)copy_n);
        }
    }
    ichor_sq_stmt_release(stmt_idx, conn_idx);
    return copy_n;
}

int64_t ichor_eco_sqlite_changes(uint64_t db_handle) {
    if (!ichor_sqlite_ensure_loaded()) return -1;
    uint32_t conn_idx = 0;
    ichor_sqlite3* db = NULL;
    if (!ichor_sq_conn_acquire(db_handle, &conn_idx, &db)) return -1;
    int rc = ichor_sq_api.changes(db);
    ichor_sq_conn_release(conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_last_insert_rowid(uint64_t db_handle) {
    if (!ichor_sqlite_ensure_loaded()) return -1;
    uint32_t conn_idx = 0;
    ichor_sqlite3* db = NULL;
    if (!ichor_sq_conn_acquire(db_handle, &conn_idx, &db)) return -1;
    int64_t rowid = ichor_sq_api.last_insert_rowid(db);
    ichor_sq_conn_release(conn_idx);
    return rowid;
}

int64_t ichor_eco_sqlite_errcode(uint64_t db_handle) {
    if (!ichor_sqlite_ensure_loaded()) return -1;
    uint32_t conn_idx = 0;
    ichor_sqlite3* db = NULL;
    if (!ichor_sq_conn_acquire(db_handle, &conn_idx, &db)) return -1;
    int rc = ichor_sq_api.errcode(db);
    ichor_sq_conn_release(conn_idx);
    return (int64_t)rc;
}

int64_t ichor_eco_sqlite_errmsg(uint64_t db_handle, uint64_t dst_ptr, int64_t dst_cap) {
    if (!ichor_sqlite_ensure_loaded() || dst_cap < 0 || dst_cap > INT_MAX ||
        (dst_ptr == 0u && dst_cap > 0)) {
        return -1;
    }
    uint32_t conn_idx = 0;
    ichor_sqlite3* db = NULL;
    if (!ichor_sq_conn_acquire(db_handle, &conn_idx, &db)) return -1;
    const char* msg = ichor_sq_api.errmsg(db);
    int64_t res = 0;
    if (msg) {
        size_t len = strlen(msg);
        if (len > (size_t)INT_MAX) len = (size_t)INT_MAX;
        if (dst_ptr == 0u && dst_cap == 0) {
            res = (int64_t)len;
        } else if (dst_cap > 0 && len > 0) {
            int64_t copy_n = ((int64_t)len < dst_cap) ? (int64_t)len : dst_cap;
            memcpy((void*)(uintptr_t)dst_ptr, msg, (size_t)copy_n);
            res = copy_n;
        }
    }
    ichor_sq_conn_release(conn_idx);
    return res;
}

int64_t ichor_eco_sqlite_busy_timeout(uint64_t db_handle, int64_t ms) {
    if (!ichor_sqlite_ensure_loaded() || ms < 0 || ms > INT_MAX) return -1;
    uint32_t conn_idx = 0;
    ichor_sqlite3* db = NULL;
    if (!ichor_sq_conn_acquire(db_handle, &conn_idx, &db)) return -1;
    int rc = ichor_sq_api.busy_timeout(db, (int)ms);
    ichor_sq_conn_release(conn_idx);
    return (int64_t)rc;
}

/* ============================================================================
 * 4. Headless / Native GPU Surface & 2D Rasterizer Bridge (eco_gpu_*)
 * ============================================================================ */

typedef struct {
    int64_t width;
    int64_t height;
    int64_t frame_count;
    uint8_t* pixels; /* RGBA8: width * height * 4 */
} ichor_gpu_surface_t;

int64_t ichor_eco_gpu_backend_kind(void) {
    /* 0 = headless software rasterizer (CI-safe default; native GPU hooks plug in here) */
    return 0;
}

uint64_t ichor_eco_gpu_surface_create(int64_t width, int64_t height) {
    if (width <= 0 || height <= 0 || width > 8192 || height > 8192) return 0;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)calloc(1, sizeof(ichor_gpu_surface_t));
    if (!s) return 0;
    size_t byte_len = (size_t)width * (size_t)height * 4;
    s->pixels = (uint8_t*)calloc(1, byte_len);
    if (!s->pixels) {
        free(s);
        return 0;
    }
    s->width = width;
    s->height = height;
    s->frame_count = 0;
    return (uint64_t)(uintptr_t)s;
}

int64_t ichor_eco_gpu_surface_resize(uint64_t handle, int64_t width, int64_t height) {
    if (handle == 0 || width <= 0 || height <= 0 || width > 8192 || height > 8192) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    size_t byte_len = (size_t)width * (size_t)height * 4;
    uint8_t* np = (uint8_t*)calloc(1, byte_len);
    if (!np) return -12;
    free(s->pixels);
    s->pixels = np;
    s->width = width;
    s->height = height;
    return 0;
}

int64_t ichor_eco_gpu_surface_width(uint64_t handle) {
    if (handle == 0) return 0;
    return ((ichor_gpu_surface_t*)(uintptr_t)handle)->width;
}

int64_t ichor_eco_gpu_surface_height(uint64_t handle) {
    if (handle == 0) return 0;
    return ((ichor_gpu_surface_t*)(uintptr_t)handle)->height;
}

int64_t ichor_eco_gpu_surface_destroy(uint64_t handle) {
    if (handle == 0) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    free(s->pixels);
    free(s);
    return 0;
}

static inline void ichor_gpu_blend_pixel(ichor_gpu_surface_t* s, int64_t x, int64_t y, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    if (x < 0 || y < 0 || x >= s->width || y >= s->height || a == 0) return;
    size_t idx = ((size_t)y * (size_t)s->width + (size_t)x) * 4;
    if (a == 255) {
        s->pixels[idx + 0] = r;
        s->pixels[idx + 1] = g;
        s->pixels[idx + 2] = b;
        s->pixels[idx + 3] = 255;
    } else {
        uint32_t inv = 255 - a;
        s->pixels[idx + 0] = (uint8_t)((r * a + s->pixels[idx + 0] * inv) / 255);
        s->pixels[idx + 1] = (uint8_t)((g * a + s->pixels[idx + 1] * inv) / 255);
        s->pixels[idx + 2] = (uint8_t)((b * a + s->pixels[idx + 2] * inv) / 255);
        s->pixels[idx + 3] = (uint8_t)(a + (s->pixels[idx + 3] * inv) / 255);
    }
}

int64_t ichor_eco_gpu_clear(uint64_t handle, int64_t rgba) {
    if (handle == 0) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    uint8_t r = (uint8_t)((rgba >> 24) & 0xFF);
    uint8_t g = (uint8_t)((rgba >> 16) & 0xFF);
    uint8_t b = (uint8_t)((rgba >> 8) & 0xFF);
    uint8_t a = (uint8_t)(rgba & 0xFF);
    size_t total = (size_t)s->width * (size_t)s->height;
    for (size_t i = 0; i < total; i++) {
        s->pixels[i * 4 + 0] = r;
        s->pixels[i * 4 + 1] = g;
        s->pixels[i * 4 + 2] = b;
        s->pixels[i * 4 + 3] = a;
    }
    return 0;
}

int64_t ichor_eco_gpu_fill_rect(uint64_t handle, int64_t x, int64_t y, int64_t w, int64_t h, int64_t rgba) {
    if (handle == 0) return -1;
    if (w <= 0 || h <= 0) return 0;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    uint8_t r = (uint8_t)((rgba >> 24) & 0xFF);
    uint8_t g = (uint8_t)((rgba >> 16) & 0xFF);
    uint8_t b = (uint8_t)((rgba >> 8) & 0xFF);
    uint8_t a = (uint8_t)(rgba & 0xFF);
    int64_t x0 = x < 0 ? 0 : x;
    int64_t y0 = y < 0 ? 0 : y;
    int64_t x_end = ichor_sat_add_i64(x, w);
    int64_t y_end = ichor_sat_add_i64(y, h);
    int64_t x1 = x_end > s->width ? s->width : x_end;
    int64_t y1 = y_end > s->height ? s->height : y_end;
    for (int64_t py = y0; py < y1; py++) {
        for (int64_t px = x0; px < x1; px++) {
            ichor_gpu_blend_pixel(s, px, py, r, g, b, a);
        }
    }
    return 0;
}

int64_t ichor_eco_gpu_stroke_rect(uint64_t handle, int64_t x, int64_t y, int64_t w, int64_t h, int64_t thickness, int64_t rgba) {
    if (handle == 0 || thickness <= 0) return -1;
    if (w <= 0 || h <= 0) return 0;
    int64_t y_bot = ichor_sat_sub_i64(ichor_sat_add_i64(y, h), thickness);
    int64_t x_right = ichor_sat_sub_i64(ichor_sat_add_i64(x, w), thickness);
    int64_t y_mid = ichor_sat_add_i64(y, thickness);
    int64_t h_mid = ichor_sat_sub_i64(h, ichor_sat_mul_i64(2, thickness));
    ichor_eco_gpu_fill_rect(handle, x, y, w, thickness, rgba);
    ichor_eco_gpu_fill_rect(handle, x, y_bot, w, thickness, rgba);
    if (h_mid > 0) {
        ichor_eco_gpu_fill_rect(handle, x, y_mid, thickness, h_mid, rgba);
        ichor_eco_gpu_fill_rect(handle, x_right, y_mid, thickness, h_mid, rgba);
    }
    return 0;
}

int64_t ichor_eco_gpu_fill_rounded_rect(uint64_t handle, int64_t x, int64_t y, int64_t w, int64_t h, int64_t radius, int64_t rgba) {
    if (handle == 0 || w <= 0 || h <= 0) return -1;
    if (radius <= 0) return ichor_eco_gpu_fill_rect(handle, x, y, w, h, rgba);
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    int64_t rad = radius;
    if (rad > w / 2) rad = w / 2;
    if (rad > h / 2) rad = h / 2;
    uint8_t r = (uint8_t)((rgba >> 24) & 0xFF);
    uint8_t g = (uint8_t)((rgba >> 16) & 0xFF);
    uint8_t b = (uint8_t)((rgba >> 8) & 0xFF);
    uint8_t a = (uint8_t)(rgba & 0xFF);
    int64_t x0 = x < 0 ? 0 : x;
    int64_t y0 = y < 0 ? 0 : y;
    int64_t x_end = ichor_sat_add_i64(x, w);
    int64_t y_end = ichor_sat_add_i64(y, h);
    int64_t x1 = x_end > s->width ? s->width : x_end;
    int64_t y1 = y_end > s->height ? s->height : y_end;
    int64_t left_inner = ichor_sat_add_i64(x, rad);
    int64_t right_inner = ichor_sat_sub_i64(x_end, rad);
    int64_t top_inner = ichor_sat_add_i64(y, rad);
    int64_t bot_inner = ichor_sat_sub_i64(y_end, rad);
    double rad_d = (double)rad;
    double r2 = rad_d * rad_d;
    for (int64_t py = y0; py < y1; py++) {
        for (int64_t px = x0; px < x1; px++) {
            double dx = 0.0, dy = 0.0;
            if (px < left_inner) dx = (double)left_inner - (double)px;
            else if (px >= right_inner) dx = (double)px - ((double)right_inner - 1.0);
            if (py < top_inner) dy = (double)top_inner - (double)py;
            else if (py >= bot_inner) dy = (double)py - ((double)bot_inner - 1.0);
            if (dx > 0.0 && dy > 0.0) {
                double dist2 = dx * dx + dy * dy;
                if (dist2 > r2) continue;
            }
            ichor_gpu_blend_pixel(s, px, py, r, g, b, a);
        }
    }
    return 0;
}

int64_t ichor_eco_gpu_draw_line(uint64_t handle, int64_t x0, int64_t y0, int64_t x1, int64_t y1, int64_t thickness, int64_t rgba) {
    if (handle == 0) return -1;
    int64_t t = thickness > 0 ? thickness : 1;
    uint64_t udx = ichor_abs_diff_i64(x1, x0);
    uint64_t udy = ichor_abs_diff_i64(y1, y0);
    if (udx > (uint64_t)(INT64_MAX / 4) || udy > (uint64_t)(INT64_MAX / 4)) {
        return -EINVAL;
    }
    int64_t dx = (int64_t)udx;
    int64_t dy = (int64_t)udy;
    int64_t sx = x0 < x1 ? 1 : -1;
    int64_t sy = y0 < y1 ? 1 : -1;
    int64_t err = dx - dy;
    int64_t cx = x0, cy = y0;
    int64_t half_t = t / 2;
    while (1) {
        ichor_eco_gpu_fill_rect(handle, ichor_sat_sub_i64(cx, half_t), ichor_sat_sub_i64(cy, half_t), t, t, rgba);
        if (cx == x1 && cy == y1) break;
        int64_t e2 = 2 * err;
        if (e2 > -dy) { err -= dy; cx += sx; }
        if (e2 < dx) { err += dx; cy += sy; }
    }
    return 0;
}

/* Crisp 5x7 ASCII bitmap font (32..95 uppercase + digits + punctuation; lowercase maps to uppercase) */
static void ichor_gpu_glyph_5x7(char c, uint8_t rows[7]) {
    if (c >= 'a' && c <= 'z') c = (char)(c - 'a' + 'A');
    static const uint8_t blank[7] = {0,0,0,0,0,0,0};
    memcpy(rows, blank, 7);
    switch (c) {
        case '0': { const uint8_t g[7]={0x0E,0x11,0x13,0x15,0x19,0x11,0x0E}; memcpy(rows,g,7); break; }
        case '1': { const uint8_t g[7]={0x04,0x0C,0x04,0x04,0x04,0x04,0x0E}; memcpy(rows,g,7); break; }
        case '2': { const uint8_t g[7]={0x0E,0x11,0x01,0x02,0x04,0x08,0x1F}; memcpy(rows,g,7); break; }
        case '3': { const uint8_t g[7]={0x1F,0x02,0x04,0x02,0x01,0x11,0x0E}; memcpy(rows,g,7); break; }
        case '4': { const uint8_t g[7]={0x02,0x06,0x0A,0x12,0x1F,0x02,0x02}; memcpy(rows,g,7); break; }
        case '5': { const uint8_t g[7]={0x1F,0x10,0x1E,0x01,0x01,0x11,0x0E}; memcpy(rows,g,7); break; }
        case '6': { const uint8_t g[7]={0x06,0x08,0x10,0x1E,0x11,0x11,0x0E}; memcpy(rows,g,7); break; }
        case '7': { const uint8_t g[7]={0x1F,0x01,0x02,0x04,0x08,0x08,0x08}; memcpy(rows,g,7); break; }
        case '8': { const uint8_t g[7]={0x0E,0x11,0x11,0x0E,0x11,0x11,0x0E}; memcpy(rows,g,7); break; }
        case '9': { const uint8_t g[7]={0x0E,0x11,0x11,0x0F,0x01,0x02,0x0C}; memcpy(rows,g,7); break; }
        case 'A': { const uint8_t g[7]={0x0E,0x11,0x11,0x1F,0x11,0x11,0x11}; memcpy(rows,g,7); break; }
        case 'B': { const uint8_t g[7]={0x1E,0x11,0x11,0x1E,0x11,0x11,0x1E}; memcpy(rows,g,7); break; }
        case 'C': { const uint8_t g[7]={0x0E,0x11,0x10,0x10,0x10,0x11,0x0E}; memcpy(rows,g,7); break; }
        case 'D': { const uint8_t g[7]={0x1C,0x12,0x11,0x11,0x11,0x12,0x1C}; memcpy(rows,g,7); break; }
        case 'E': { const uint8_t g[7]={0x1F,0x10,0x10,0x1E,0x10,0x10,0x1F}; memcpy(rows,g,7); break; }
        case 'F': { const uint8_t g[7]={0x1F,0x10,0x10,0x1E,0x10,0x10,0x10}; memcpy(rows,g,7); break; }
        case 'G': { const uint8_t g[7]={0x0E,0x11,0x10,0x17,0x11,0x11,0x0F}; memcpy(rows,g,7); break; }
        case 'H': { const uint8_t g[7]={0x11,0x11,0x11,0x1F,0x11,0x11,0x11}; memcpy(rows,g,7); break; }
        case 'I': { const uint8_t g[7]={0x0E,0x04,0x04,0x04,0x04,0x04,0x0E}; memcpy(rows,g,7); break; }
        case 'J': { const uint8_t g[7]={0x07,0x02,0x02,0x02,0x02,0x12,0x0C}; memcpy(rows,g,7); break; }
        case 'K': { const uint8_t g[7]={0x11,0x12,0x14,0x18,0x14,0x12,0x11}; memcpy(rows,g,7); break; }
        case 'L': { const uint8_t g[7]={0x10,0x10,0x10,0x10,0x10,0x10,0x1F}; memcpy(rows,g,7); break; }
        case 'M': { const uint8_t g[7]={0x11,0x1B,0x15,0x15,0x11,0x11,0x11}; memcpy(rows,g,7); break; }
        case 'N': { const uint8_t g[7]={0x11,0x19,0x15,0x13,0x11,0x11,0x11}; memcpy(rows,g,7); break; }
        case 'O': { const uint8_t g[7]={0x0E,0x11,0x11,0x11,0x11,0x11,0x0E}; memcpy(rows,g,7); break; }
        case 'P': { const uint8_t g[7]={0x1E,0x11,0x11,0x1E,0x10,0x10,0x10}; memcpy(rows,g,7); break; }
        case 'Q': { const uint8_t g[7]={0x0E,0x11,0x11,0x11,0x15,0x12,0x0D}; memcpy(rows,g,7); break; }
        case 'R': { const uint8_t g[7]={0x1E,0x11,0x11,0x1E,0x14,0x12,0x11}; memcpy(rows,g,7); break; }
        case 'S': { const uint8_t g[7]={0x0F,0x10,0x10,0x0E,0x01,0x01,0x1E}; memcpy(rows,g,7); break; }
        case 'T': { const uint8_t g[7]={0x1F,0x04,0x04,0x04,0x04,0x04,0x04}; memcpy(rows,g,7); break; }
        case 'U': { const uint8_t g[7]={0x11,0x11,0x11,0x11,0x11,0x11,0x0E}; memcpy(rows,g,7); break; }
        case 'V': { const uint8_t g[7]={0x11,0x11,0x11,0x11,0x11,0x0A,0x04}; memcpy(rows,g,7); break; }
        case 'W': { const uint8_t g[7]={0x11,0x11,0x11,0x15,0x15,0x1B,0x11}; memcpy(rows,g,7); break; }
        case 'X': { const uint8_t g[7]={0x11,0x11,0x0A,0x04,0x0A,0x11,0x11}; memcpy(rows,g,7); break; }
        case 'Y': { const uint8_t g[7]={0x11,0x11,0x0A,0x04,0x04,0x04,0x04}; memcpy(rows,g,7); break; }
        case 'Z': { const uint8_t g[7]={0x1F,0x01,0x02,0x04,0x08,0x10,0x1F}; memcpy(rows,g,7); break; }
        case ':': { const uint8_t g[7]={0x00,0x04,0x04,0x00,0x04,0x04,0x00}; memcpy(rows,g,7); break; }
        case '.': { const uint8_t g[7]={0x00,0x00,0x00,0x00,0x00,0x0C,0x0C}; memcpy(rows,g,7); break; }
        case '-': { const uint8_t g[7]={0x00,0x00,0x00,0x1F,0x00,0x00,0x00}; memcpy(rows,g,7); break; }
        case '/': { const uint8_t g[7]={0x01,0x02,0x02,0x04,0x08,0x08,0x10}; memcpy(rows,g,7); break; }
        case '%': { const uint8_t g[7]={0x18,0x19,0x02,0x04,0x08,0x13,0x03}; memcpy(rows,g,7); break; }
        case '+': { const uint8_t g[7]={0x00,0x04,0x04,0x1F,0x04,0x04,0x00}; memcpy(rows,g,7); break; }
        case '_': { const uint8_t g[7]={0x00,0x00,0x00,0x00,0x00,0x00,0x1F}; memcpy(rows,g,7); break; }
        default: break;
    }
}

int64_t ichor_eco_gpu_draw_text(uint64_t handle, int64_t x, int64_t y, uint64_t ptr, int64_t len, int64_t scale, int64_t rgba) {
    if (handle == 0 || ptr == 0 || len <= 0) return 0;
    int64_t sc = scale > 0 ? scale : 1;
    const char* s = (const char*)(uintptr_t)ptr;
    int64_t cx = x;
    int64_t step = ichor_sat_mul_i64(6, sc);
    for (int64_t i = 0; i < len; i++) {
        uint8_t rows[7];
        ichor_gpu_glyph_5x7(s[i], rows);
        for (int row = 0; row < 7; row++) {
            int64_t py = ichor_sat_add_i64(y, ichor_sat_mul_i64((int64_t)row, sc));
            for (int col = 0; col < 5; col++) {
                if (rows[row] & (1 << (4 - col))) {
                    int64_t px = ichor_sat_add_i64(cx, ichor_sat_mul_i64((int64_t)col, sc));
                    ichor_eco_gpu_fill_rect(handle, px, py, sc, sc, rgba);
                }
            }
        }
        cx = ichor_sat_add_i64(cx, step);
    }
    return len;
}

int64_t ichor_eco_gpu_read_pixel(uint64_t handle, int64_t x, int64_t y) {
    if (handle == 0) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    if (x < 0 || y < 0 || x >= s->width || y >= s->height) return -1;
    size_t idx = ((size_t)y * (size_t)s->width + (size_t)x) * 4;
    return ((int64_t)s->pixels[idx + 0] << 24)
         | ((int64_t)s->pixels[idx + 1] << 16)
         | ((int64_t)s->pixels[idx + 2] << 8)
         | ((int64_t)s->pixels[idx + 3]);
}

int64_t ichor_eco_gpu_present(uint64_t handle) {
    if (handle == 0) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    if (s->frame_count < INT64_MAX) {
        s->frame_count += 1;
    }
    return s->frame_count;
}

int64_t ichor_eco_gpu_export_ppm(uint64_t handle, uint64_t path_ptr, int64_t path_len) {
    if (handle == 0 || path_ptr == 0 || path_len <= 0 || path_len >= 4096) return -1;
    ichor_gpu_surface_t* s = (ichor_gpu_surface_t*)(uintptr_t)handle;
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    FILE* f = fopen(path_buf, "wb");
    if (!f) return -errno;
    fprintf(f, "P6\n%lld %lld\n255\n", (long long)s->width, (long long)s->height);
    size_t total = (size_t)s->width * (size_t)s->height;
    for (size_t i = 0; i < total; i++) {
        fputc(s->pixels[i * 4 + 0], f);
        fputc(s->pixels[i * 4 + 1], f);
        fputc(s->pixels[i * 4 + 2], f);
    }
    fclose(f);
    return 0;
}

/* ============================================================================
 * 5. Dynamic OpenSSL 1.1 / 3.x Memory-BIO TLS Bridge (eco_tls_*)
 *    Loads libssl and libcrypto via dlopen (POSIX) or LoadLibraryA (Win32) at
 *    runtime so no mandatory -lssl / -lcrypto linker flags are required.
 *    Uses memory BIOs exclusively (zero blocking socket I/O in C).
 * ============================================================================ */

typedef struct ichor_ossl_ssl_method ichor_ossl_ssl_method;
typedef struct ichor_ossl_ssl_ctx ichor_ossl_ssl_ctx;
typedef struct ichor_ossl_ssl ichor_ossl_ssl;
typedef struct ichor_ossl_bio_method ichor_ossl_bio_method;
typedef struct ichor_ossl_bio ichor_ossl_bio;
typedef struct ichor_ossl_x509 ichor_ossl_x509;
typedef struct ichor_ossl_x509_store ichor_ossl_x509_store;
typedef struct ichor_ossl_x509_verify_param ichor_ossl_x509_verify_param;
typedef struct ichor_ossl_evp_pkey ichor_ossl_evp_pkey;

#define ICHOR_SSL_VERIFY_NONE 0
#define ICHOR_SSL_VERIFY_PEER 1
#define ICHOR_SSL_FILETYPE_PEM 1
#define ICHOR_SSL_CTRL_EXTRA_CHAIN_CERT 14
#define ICHOR_SSL_CTRL_SET_TLSEXT_HOSTNAME 55
#define ICHOR_SSL_CTRL_CLEAR_EXTRA_CHAIN_CERTS 83
#define ICHOR_SSL_CTRL_SET_MIN_PROTO_VERSION 123
#define ICHOR_TLSEXT_NAMETYPE_HOST_NAME 0
#define ICHOR_TLS1_2_VERSION 0x0303
#define ICHOR_SSL_ERROR_NONE 0
#define ICHOR_SSL_ERROR_SSL 1
#define ICHOR_SSL_ERROR_WANT_READ 2
#define ICHOR_SSL_ERROR_WANT_WRITE 3
#define ICHOR_SSL_ERROR_SYSCALL 5
#define ICHOR_SSL_ERROR_ZERO_RETURN 6
#define ICHOR_BIO_CTRL_PENDING 10
#define ICHOR_BIO_C_SET_BUF_MEM_EOF_RETURN 130
#define ICHOR_SSL_TLSEXT_ERR_OK 0
#define ICHOR_SSL_TLSEXT_ERR_NOACK 3
#define ICHOR_OPENSSL_NPN_NEGOTIATED 1

typedef int (*ichor_ossl_alpn_select_cb_t)(
    ichor_ossl_ssl* ssl,
    const unsigned char** out,
    unsigned char* outlen,
    const unsigned char* in,
    unsigned int inlen,
    void* arg
);

typedef const ichor_ossl_ssl_method* (*ichor_tls_method_fn)(void);
typedef ichor_ossl_ssl_ctx* (*ichor_ssl_ctx_new_fn)(const ichor_ossl_ssl_method*);
typedef void (*ichor_ssl_ctx_free_fn)(ichor_ossl_ssl_ctx*);
typedef long (*ichor_ssl_ctx_ctrl_fn)(ichor_ossl_ssl_ctx*, int, long, void*);
typedef void (*ichor_ssl_ctx_set_verify_fn)(ichor_ossl_ssl_ctx*, int, void*);
typedef int (*ichor_ssl_ctx_set_default_verify_paths_fn)(ichor_ossl_ssl_ctx*);
typedef int (*ichor_ssl_ctx_load_verify_locations_fn)(ichor_ossl_ssl_ctx*, const char*, const char*);
typedef ichor_ossl_x509_store* (*ichor_ssl_ctx_get_cert_store_fn)(const ichor_ossl_ssl_ctx*);
typedef int (*ichor_ssl_ctx_use_cert_file_fn)(ichor_ossl_ssl_ctx*, const char*, int);
typedef int (*ichor_ssl_ctx_use_cert_chain_file_fn)(ichor_ossl_ssl_ctx*, const char*);
typedef int (*ichor_ssl_ctx_use_key_file_fn)(ichor_ossl_ssl_ctx*, const char*, int);
typedef int (*ichor_ssl_ctx_use_cert_fn)(ichor_ossl_ssl_ctx*, ichor_ossl_x509*);
typedef int (*ichor_ssl_ctx_use_key_fn)(ichor_ossl_ssl_ctx*, ichor_ossl_evp_pkey*);
typedef int (*ichor_ssl_ctx_check_key_fn)(const ichor_ossl_ssl_ctx*);
typedef int (*ichor_ssl_ctx_set_alpn_protos_fn)(ichor_ossl_ssl_ctx*, const unsigned char*, unsigned int);
typedef void (*ichor_ssl_ctx_set_alpn_select_cb_fn)(ichor_ossl_ssl_ctx*, ichor_ossl_alpn_select_cb_t, void*);
typedef int (*ichor_ssl_select_next_proto_fn)(unsigned char**, unsigned char*, const unsigned char*, unsigned int, const unsigned char*, unsigned int);
typedef ichor_ossl_ssl* (*ichor_ssl_new_fn)(ichor_ossl_ssl_ctx*);
typedef void (*ichor_ssl_free_fn)(ichor_ossl_ssl*);
typedef void (*ichor_ssl_set_bio_fn)(ichor_ossl_ssl*, ichor_ossl_bio*, ichor_ossl_bio*);
typedef void (*ichor_ssl_set_state_fn)(ichor_ossl_ssl*);
typedef int (*ichor_ssl_do_handshake_fn)(ichor_ossl_ssl*);
typedef int (*ichor_ssl_read_fn)(ichor_ossl_ssl*, void*, int);
typedef int (*ichor_ssl_write_fn)(ichor_ossl_ssl*, const void*, int);
typedef int (*ichor_ssl_shutdown_fn)(ichor_ossl_ssl*);
typedef int (*ichor_ssl_get_error_fn)(const ichor_ossl_ssl*, int);
typedef long (*ichor_ssl_get_verify_result_fn)(const ichor_ossl_ssl*);
typedef long (*ichor_ssl_ctrl_fn)(ichor_ossl_ssl*, int, long, void*);
typedef int (*ichor_ssl_set1_host_fn)(ichor_ossl_ssl*, const char*);
typedef ichor_ossl_x509_verify_param* (*ichor_ssl_get0_param_fn)(ichor_ossl_ssl*);
typedef int (*ichor_x509_verify_param_set1_ip_asc_fn)(ichor_ossl_x509_verify_param*, const char*);
typedef void (*ichor_ssl_get0_alpn_selected_fn)(const ichor_ossl_ssl*, const unsigned char**, unsigned int*);
typedef int (*ichor_ssl_version_fn)(const ichor_ossl_ssl*);
typedef const char* (*ichor_ssl_get_servername_fn)(const ichor_ossl_ssl*, int);
typedef const ichor_ossl_bio_method* (*ichor_bio_s_mem_fn)(void);
typedef ichor_ossl_bio* (*ichor_bio_new_fn)(const ichor_ossl_bio_method*);
typedef ichor_ossl_bio* (*ichor_bio_new_mem_buf_fn)(const void*, int);
typedef int (*ichor_bio_free_fn)(ichor_ossl_bio*);
typedef int (*ichor_bio_read_fn)(ichor_ossl_bio*, void*, int);
typedef int (*ichor_bio_write_fn)(ichor_ossl_bio*, const void*, int);
typedef long (*ichor_bio_ctrl_fn)(ichor_ossl_bio*, int, long, void*);
typedef ichor_ossl_x509* (*ichor_pem_read_bio_x509_fn)(ichor_ossl_bio*, ichor_ossl_x509**, void*, void*);
typedef ichor_ossl_evp_pkey* (*ichor_pem_read_bio_pkey_fn)(ichor_ossl_bio*, ichor_ossl_evp_pkey**, void*, void*);
typedef void (*ichor_x509_free_fn)(ichor_ossl_x509*);
typedef void (*ichor_evp_pkey_free_fn)(ichor_ossl_evp_pkey*);
typedef int (*ichor_x509_store_add_cert_fn)(ichor_ossl_x509_store*, ichor_ossl_x509*);
typedef void (*ichor_err_clear_error_fn)(void);

typedef struct {
    int initialized;
    int available;
    void* ssl_lib;
    void* crypto_lib;
    ichor_tls_method_fn tls_client_method;
    ichor_tls_method_fn tls_server_method;
    ichor_ssl_ctx_new_fn ssl_ctx_new;
    ichor_ssl_ctx_free_fn ssl_ctx_free;
    ichor_ssl_ctx_ctrl_fn ssl_ctx_ctrl;
    ichor_ssl_ctx_set_verify_fn ssl_ctx_set_verify;
    ichor_ssl_ctx_set_default_verify_paths_fn ssl_ctx_set_default_verify_paths;
    ichor_ssl_ctx_load_verify_locations_fn ssl_ctx_load_verify_locations;
    ichor_ssl_ctx_get_cert_store_fn ssl_ctx_get_cert_store;
    ichor_ssl_ctx_use_cert_file_fn ssl_ctx_use_cert_file;
    ichor_ssl_ctx_use_cert_chain_file_fn ssl_ctx_use_cert_chain_file;
    ichor_ssl_ctx_use_key_file_fn ssl_ctx_use_key_file;
    ichor_ssl_ctx_use_cert_fn ssl_ctx_use_cert;
    ichor_ssl_ctx_use_key_fn ssl_ctx_use_key;
    ichor_ssl_ctx_check_key_fn ssl_ctx_check_key;
    ichor_ssl_ctx_set_alpn_protos_fn ssl_ctx_set_alpn_protos;
    ichor_ssl_ctx_set_alpn_select_cb_fn ssl_ctx_set_alpn_select_cb;
    ichor_ssl_select_next_proto_fn ssl_select_next_proto;
    ichor_ssl_new_fn ssl_new;
    ichor_ssl_free_fn ssl_free;
    ichor_ssl_set_bio_fn ssl_set_bio;
    ichor_ssl_set_state_fn ssl_set_connect_state;
    ichor_ssl_set_state_fn ssl_set_accept_state;
    ichor_ssl_do_handshake_fn ssl_do_handshake;
    ichor_ssl_read_fn ssl_read;
    ichor_ssl_write_fn ssl_write;
    ichor_ssl_shutdown_fn ssl_shutdown;
    ichor_ssl_get_error_fn ssl_get_error;
    ichor_ssl_get_verify_result_fn ssl_get_verify_result;
    ichor_ssl_ctrl_fn ssl_ctrl;
    ichor_ssl_set1_host_fn ssl_set1_host;
    ichor_ssl_get0_param_fn ssl_get0_param;
    ichor_x509_verify_param_set1_ip_asc_fn x509_verify_param_set1_ip_asc;
    ichor_ssl_get0_alpn_selected_fn ssl_get0_alpn_selected;
    ichor_ssl_version_fn ssl_version;
    ichor_ssl_get_servername_fn ssl_get_servername;
    ichor_bio_s_mem_fn bio_s_mem;
    ichor_bio_new_fn bio_new;
    ichor_bio_new_mem_buf_fn bio_new_mem_buf;
    ichor_bio_free_fn bio_free;
    ichor_bio_read_fn bio_read;
    ichor_bio_write_fn bio_write;
    ichor_bio_ctrl_fn bio_ctrl;
    ichor_pem_read_bio_x509_fn pem_read_bio_x509;
    ichor_pem_read_bio_pkey_fn pem_read_bio_pkey;
    ichor_x509_free_fn x509_free;
    ichor_evp_pkey_free_fn evp_pkey_free;
    ichor_x509_store_add_cert_fn x509_store_add_cert;
    ichor_err_clear_error_fn err_clear_error;
    int (*openssl_init_ssl)(uint64_t, const void*);
    int (*openssl_init_crypto)(uint64_t, const void*);
    void (*openssl_thread_stop)(void);
} ichor_tls_api_t;

static ichor_tls_api_t ichor_tls_api = {0};

#ifdef _WIN32
static volatile LONG ichor_tls_ready = 0;
#else
static _Atomic int ichor_tls_ready = 0;

#if defined(__linux__) && (defined(__GNUC__) || defined(__clang__))
extern void ichor_task_rt_shutdown_default(void) __attribute__((weak));
#endif

static void ichor_eco_tls_atexit(void) {
    /* Ensure default async worker threads exit BEFORE OpenSSL's OPENSSL_cleanup()
     * tears down global state and deletes pthread_key_t destructors. */
#if defined(__linux__) && (defined(__GNUC__) || defined(__clang__))
    if (ichor_task_rt_shutdown_default) {
        ichor_task_rt_shutdown_default();
    }
#elif defined(__APPLE__)
    void (*fn)(void) = (void (*)(void))(uintptr_t)dlsym(RTLD_DEFAULT, "ichor_task_rt_shutdown_default");
    if (fn) {
        fn();
    }
#endif
}
#endif

void ichor_tls_thread_stop(void);
void ichor_tls_thread_stop(void) {
#ifdef _WIN32
    int ready = InterlockedCompareExchange(&ichor_tls_ready, 0, 0) != 0;
#else
    int ready = atomic_load_explicit(&ichor_tls_ready, memory_order_acquire) != 0;
#endif
    if (ready && ichor_tls_api.openssl_thread_stop) {
        ichor_tls_api.openssl_thread_stop();
    }
}

typedef struct {
#ifdef _WIN32
    volatile LONG refcount;
#else
    _Atomic int64_t refcount;
#endif
    unsigned char* data;
    unsigned int len;
} ichor_tls_alpn_buf_t;

typedef struct {
    ichor_ossl_ssl_ctx* ctx;
    int is_server;
#ifdef _WIN32
    volatile LONG verify_peer;
    volatile LONG refcount;
    SRWLOCK alpn_lock;
    SRWLOCK ctx_lock;
#else
    _Atomic int verify_peer;
    _Atomic int64_t refcount;
    pthread_mutex_t alpn_lock;
    pthread_rwlock_t ctx_lock;
#endif
    ichor_tls_alpn_buf_t* alpn_buf;
} ichor_tls_ctx_t;

typedef struct {
    ichor_ossl_ssl* ssl;
    ichor_ossl_bio* rbio;
    ichor_ossl_bio* wbio;
    ichor_tls_ctx_t* ctx_wrapper;
    int is_server;
#ifdef _WIN32
    SRWLOCK op_lock;
#else
    pthread_mutex_t op_lock;
#endif
} ichor_tls_session_t;

static inline int ichor_tls_ctx_get_verify_peer(ichor_tls_ctx_t* w) {
#ifdef _WIN32
    return InterlockedCompareExchange(&w->verify_peer, 0, 0) != 0 ? 1 : 0;
#else
    return atomic_load_explicit(&w->verify_peer, memory_order_acquire) != 0 ? 1 : 0;
#endif
}

static inline void ichor_tls_ctx_set_verify_peer(ichor_tls_ctx_t* w, int flag) {
#ifdef _WIN32
    (void)InterlockedExchange(&w->verify_peer, flag ? 1 : 0);
#else
    atomic_store_explicit(&w->verify_peer, flag ? 1 : 0, memory_order_release);
#endif
}

static ichor_tls_alpn_buf_t* ichor_tls_alpn_buf_new(unsigned char* data, unsigned int len) {
    ichor_tls_alpn_buf_t* b = (ichor_tls_alpn_buf_t*)malloc(sizeof(ichor_tls_alpn_buf_t));
    if (!b) return NULL;
#ifdef _WIN32
    b->refcount = 1;
#else
    atomic_init(&b->refcount, 1);
#endif
    b->data = data;
    b->len = len;
    return b;
}

static void ichor_tls_alpn_buf_retain(ichor_tls_alpn_buf_t* b) {
    if (!b) return;
#ifdef _WIN32
    (void)InterlockedIncrement(&b->refcount);
#else
    atomic_fetch_add_explicit(&b->refcount, 1, memory_order_relaxed);
#endif
}

static void ichor_tls_alpn_buf_release(ichor_tls_alpn_buf_t* b) {
    if (!b) return;
#ifdef _WIN32
    if (InterlockedDecrement(&b->refcount) == 0) {
        free(b->data);
        free(b);
    }
#else
    if (atomic_fetch_sub_explicit(&b->refcount, 1, memory_order_acq_rel) == 1) {
        free(b->data);
        free(b);
    }
#endif
}

static void ichor_tls_ctx_alpn_lock(ichor_tls_ctx_t* w) {
#ifdef _WIN32
    AcquireSRWLockExclusive(&w->alpn_lock);
#else
    (void)pthread_mutex_lock(&w->alpn_lock);
#endif
}

static void ichor_tls_ctx_alpn_unlock(ichor_tls_ctx_t* w) {
#ifdef _WIN32
    ReleaseSRWLockExclusive(&w->alpn_lock);
#else
    (void)pthread_mutex_unlock(&w->alpn_lock);
#endif
}

static inline void ichor_tls_ctx_rdlock(ichor_tls_ctx_t* w) {
#ifdef _WIN32
    AcquireSRWLockShared(&w->ctx_lock);
#else
    (void)pthread_rwlock_rdlock(&w->ctx_lock);
#endif
}

static inline void ichor_tls_ctx_rdunlock(ichor_tls_ctx_t* w) {
#ifdef _WIN32
    ReleaseSRWLockShared(&w->ctx_lock);
#else
    (void)pthread_rwlock_unlock(&w->ctx_lock);
#endif
}

static inline void ichor_tls_ctx_wrlock(ichor_tls_ctx_t* w) {
#ifdef _WIN32
    AcquireSRWLockExclusive(&w->ctx_lock);
#else
    (void)pthread_rwlock_wrlock(&w->ctx_lock);
#endif
}

static inline void ichor_tls_ctx_wrunlock(ichor_tls_ctx_t* w) {
#ifdef _WIN32
    ReleaseSRWLockExclusive(&w->ctx_lock);
#else
    (void)pthread_rwlock_unlock(&w->ctx_lock);
#endif
}

static inline void ichor_tls_sess_op_lock(ichor_tls_session_t* s) {
#ifdef _WIN32
    AcquireSRWLockExclusive(&s->op_lock);
#else
    (void)pthread_mutex_lock(&s->op_lock);
#endif
}

static inline void ichor_tls_sess_op_unlock(ichor_tls_session_t* s) {
#ifdef _WIN32
    ReleaseSRWLockExclusive(&s->op_lock);
#else
    (void)pthread_mutex_unlock(&s->op_lock);
#endif
}

static void ichor_tls_ctx_retain(ichor_tls_ctx_t* w) {
    if (!w) return;
#ifdef _WIN32
    (void)InterlockedIncrement(&w->refcount);
#else
    atomic_fetch_add_explicit(&w->refcount, 1, memory_order_relaxed);
#endif
}

static void ichor_tls_ctx_release(ichor_tls_ctx_t* w) {
    if (!w) return;
#ifdef _WIN32
    if (InterlockedDecrement(&w->refcount) == 0) {
        if (w->ctx) ichor_tls_api.ssl_ctx_free(w->ctx);
        ichor_tls_alpn_buf_release(w->alpn_buf);
        free(w);
    }
#else
    if (atomic_fetch_sub_explicit(&w->refcount, 1, memory_order_acq_rel) == 1) {
        if (w->ctx) ichor_tls_api.ssl_ctx_free(w->ctx);
        ichor_tls_alpn_buf_release(w->alpn_buf);
        (void)pthread_rwlock_destroy(&w->ctx_lock);
        (void)pthread_mutex_destroy(&w->alpn_lock);
        free(w);
    }
#endif
}

static void* ichor_tls_sym2(void* primary, void* secondary, const char* name) {
    void* p = primary ? ichor_eco_dl_sym(primary, name) : NULL;
    if (!p && secondary) {
        p = ichor_eco_dl_sym(secondary, name);
    }
    return p;
}

static void ichor_tls_load_once(void) {
#ifdef _WIN32
    const char* ssl_candidates[] = {
        "libssl-3-x64.dll",
        "libssl-1_1-x64.dll",
        "libssl-3.dll",
        "libssl-1_1.dll",
        "libssl.dll",
        NULL
    };
    const char* crypto_candidates[] = {
        "libcrypto-3-x64.dll",
        "libcrypto-1_1-x64.dll",
        "libcrypto-3.dll",
        "libcrypto-1_1.dll",
        "libcrypto.dll",
        NULL
    };
#else
    const char* ssl_candidates[] = {
        "libssl.so.3",
        "libssl.so.1.1",
        "libssl.so",
        "libssl.3.dylib",
        "libssl.1.1.dylib",
        "libssl.dylib",
        "/opt/homebrew/opt/openssl@3/lib/libssl.3.dylib",
        "/usr/local/opt/openssl@3/lib/libssl.3.dylib",
        NULL
    };
    const char* crypto_candidates[] = {
        "libcrypto.so.3",
        "libcrypto.so.1.1",
        "libcrypto.so",
        "libcrypto.3.dylib",
        "libcrypto.1.1.dylib",
        "libcrypto.dylib",
        "/opt/homebrew/opt/openssl@3/lib/libcrypto.3.dylib",
        "/usr/local/opt/openssl@3/lib/libcrypto.3.dylib",
        NULL
    };
#endif
    void* h_crypto = NULL;
    for (int i = 0; crypto_candidates[i] != NULL; i++) {
        h_crypto = ichor_eco_dl_open(crypto_candidates[i]);
        if (h_crypto != NULL) break;
    }
    void* h_ssl = NULL;
    for (int i = 0; ssl_candidates[i] != NULL; i++) {
        h_ssl = ichor_eco_dl_open(ssl_candidates[i]);
        if (h_ssl != NULL) break;
    }
    if (h_ssl == NULL) {
        ichor_tls_api.available = 0;
        ichor_tls_api.initialized = 1;
        return;
    }
    if (h_crypto == NULL) {
        h_crypto = h_ssl;
    }
    ichor_tls_api.ssl_lib = h_ssl;
    ichor_tls_api.crypto_lib = h_crypto;

    ichor_tls_api.tls_client_method = (ichor_tls_method_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "TLS_client_method");
    ichor_tls_api.tls_server_method = (ichor_tls_method_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "TLS_server_method");
    ichor_tls_api.ssl_ctx_new = (ichor_ssl_ctx_new_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_new");
    ichor_tls_api.ssl_ctx_free = (ichor_ssl_ctx_free_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_free");
    ichor_tls_api.ssl_ctx_ctrl = (ichor_ssl_ctx_ctrl_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_ctrl");
    ichor_tls_api.ssl_ctx_set_verify = (ichor_ssl_ctx_set_verify_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_set_verify");
    ichor_tls_api.ssl_ctx_set_default_verify_paths = (ichor_ssl_ctx_set_default_verify_paths_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_set_default_verify_paths");
    ichor_tls_api.ssl_ctx_load_verify_locations = (ichor_ssl_ctx_load_verify_locations_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_load_verify_locations");
    ichor_tls_api.ssl_ctx_get_cert_store = (ichor_ssl_ctx_get_cert_store_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_get_cert_store");
    ichor_tls_api.ssl_ctx_use_cert_file = (ichor_ssl_ctx_use_cert_file_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_use_certificate_file");
    ichor_tls_api.ssl_ctx_use_cert_chain_file = (ichor_ssl_ctx_use_cert_chain_file_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_use_certificate_chain_file");
    ichor_tls_api.ssl_ctx_use_key_file = (ichor_ssl_ctx_use_key_file_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_use_PrivateKey_file");
    ichor_tls_api.ssl_ctx_use_cert = (ichor_ssl_ctx_use_cert_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_use_certificate");
    ichor_tls_api.ssl_ctx_use_key = (ichor_ssl_ctx_use_key_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_use_PrivateKey");
    ichor_tls_api.ssl_ctx_check_key = (ichor_ssl_ctx_check_key_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_check_private_key");
    ichor_tls_api.ssl_ctx_set_alpn_protos = (ichor_ssl_ctx_set_alpn_protos_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_set_alpn_protos");
    ichor_tls_api.ssl_ctx_set_alpn_select_cb = (ichor_ssl_ctx_set_alpn_select_cb_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_CTX_set_alpn_select_cb");
    ichor_tls_api.ssl_select_next_proto = (ichor_ssl_select_next_proto_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_select_next_proto");
    ichor_tls_api.ssl_new = (ichor_ssl_new_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_new");
    ichor_tls_api.ssl_free = (ichor_ssl_free_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_free");
    ichor_tls_api.ssl_set_bio = (ichor_ssl_set_bio_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_set_bio");
    ichor_tls_api.ssl_set_connect_state = (ichor_ssl_set_state_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_set_connect_state");
    ichor_tls_api.ssl_set_accept_state = (ichor_ssl_set_state_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_set_accept_state");
    ichor_tls_api.ssl_do_handshake = (ichor_ssl_do_handshake_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_do_handshake");
    ichor_tls_api.ssl_read = (ichor_ssl_read_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_read");
    ichor_tls_api.ssl_write = (ichor_ssl_write_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_write");
    ichor_tls_api.ssl_shutdown = (ichor_ssl_shutdown_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_shutdown");
    ichor_tls_api.ssl_get_error = (ichor_ssl_get_error_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_get_error");
    ichor_tls_api.ssl_get_verify_result = (ichor_ssl_get_verify_result_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_get_verify_result");
    ichor_tls_api.ssl_ctrl = (ichor_ssl_ctrl_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_ctrl");
    ichor_tls_api.ssl_set1_host = (ichor_ssl_set1_host_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_set1_host");
    ichor_tls_api.ssl_get0_param = (ichor_ssl_get0_param_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_get0_param");
    ichor_tls_api.x509_verify_param_set1_ip_asc = (ichor_x509_verify_param_set1_ip_asc_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "X509_VERIFY_PARAM_set1_ip_asc");
    ichor_tls_api.ssl_get0_alpn_selected = (ichor_ssl_get0_alpn_selected_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_get0_alpn_selected");
    ichor_tls_api.ssl_version = (ichor_ssl_version_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_version");
    ichor_tls_api.ssl_get_servername = (ichor_ssl_get_servername_fn)(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "SSL_get_servername");
    ichor_tls_api.bio_s_mem = (ichor_bio_s_mem_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "BIO_s_mem");
    ichor_tls_api.bio_new = (ichor_bio_new_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "BIO_new");
    ichor_tls_api.bio_new_mem_buf = (ichor_bio_new_mem_buf_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "BIO_new_mem_buf");
    ichor_tls_api.bio_free = (ichor_bio_free_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "BIO_free");
    ichor_tls_api.bio_read = (ichor_bio_read_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "BIO_read");
    ichor_tls_api.bio_write = (ichor_bio_write_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "BIO_write");
    ichor_tls_api.bio_ctrl = (ichor_bio_ctrl_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "BIO_ctrl");
    ichor_tls_api.pem_read_bio_x509 = (ichor_pem_read_bio_x509_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "PEM_read_bio_X509");
    ichor_tls_api.pem_read_bio_pkey = (ichor_pem_read_bio_pkey_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "PEM_read_bio_PrivateKey");
    ichor_tls_api.x509_free = (ichor_x509_free_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "X509_free");
    ichor_tls_api.evp_pkey_free = (ichor_evp_pkey_free_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "EVP_PKEY_free");
    ichor_tls_api.x509_store_add_cert = (ichor_x509_store_add_cert_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "X509_STORE_add_cert");
    ichor_tls_api.err_clear_error = (ichor_err_clear_error_fn)(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "ERR_clear_error");
    ichor_tls_api.openssl_init_ssl = (int (*)(uint64_t, const void*))(uintptr_t)ichor_tls_sym2(h_ssl, h_crypto, "OPENSSL_init_ssl");
    ichor_tls_api.openssl_init_crypto = (int (*)(uint64_t, const void*))(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "OPENSSL_init_crypto");
    ichor_tls_api.openssl_thread_stop = (void (*)(void))(uintptr_t)ichor_tls_sym2(h_crypto, h_ssl, "OPENSSL_thread_stop");

    ichor_tls_api.available = (
        ichor_tls_api.tls_client_method && ichor_tls_api.tls_server_method &&
        ichor_tls_api.ssl_ctx_new && ichor_tls_api.ssl_ctx_free &&
        ichor_tls_api.ssl_ctx_ctrl && ichor_tls_api.ssl_ctx_set_verify &&
        ichor_tls_api.ssl_new && ichor_tls_api.ssl_free &&
        ichor_tls_api.ssl_set_bio && ichor_tls_api.ssl_set_connect_state &&
        ichor_tls_api.ssl_set_accept_state && ichor_tls_api.ssl_do_handshake &&
        ichor_tls_api.ssl_read && ichor_tls_api.ssl_write &&
        ichor_tls_api.ssl_shutdown && ichor_tls_api.ssl_get_error &&
        ichor_tls_api.ssl_ctrl && ichor_tls_api.bio_s_mem &&
        ichor_tls_api.bio_new && ichor_tls_api.bio_free &&
        ichor_tls_api.bio_read && ichor_tls_api.bio_write &&
        ichor_tls_api.bio_ctrl
    ) ? 1 : 0;
#ifndef _WIN32
    if (ichor_tls_api.available) {
        /* Eagerly initialize OpenSSL so its atexit(OPENSSL_cleanup) handler is
         * registered BEFORE we register ichor_eco_tls_atexit. Because atexit runs
         * in LIFO order, ichor_eco_tls_atexit will shut down and join async worker
         * threads while OpenSSL is still alive so per-thread state is freed cleanly. */
        if (ichor_tls_api.openssl_init_ssl) {
            (void)ichor_tls_api.openssl_init_ssl(0, NULL);
        } else if (ichor_tls_api.openssl_init_crypto) {
            (void)ichor_tls_api.openssl_init_crypto(0, NULL);
        }
        (void)atexit(ichor_eco_tls_atexit);
    }
#endif
    ichor_tls_api.initialized = 1;
#ifdef _WIN32
    (void)InterlockedExchange(&ichor_tls_ready, 1);
#else
    atomic_store_explicit(&ichor_tls_ready, 1, memory_order_release);
#endif
}

#ifdef _WIN32
static INIT_ONCE ichor_tls_once = INIT_ONCE_STATIC_INIT;
static BOOL CALLBACK ichor_tls_init_cb(PINIT_ONCE once, PVOID param, PVOID* ctx) {
    (void)once;
    (void)param;
    (void)ctx;
    ichor_tls_load_once();
    return TRUE;
}
#else
static pthread_once_t ichor_tls_once = PTHREAD_ONCE_INIT;
#endif

static int ichor_tls_ensure_loaded(void) {
#ifdef _WIN32
    (void)InitOnceExecuteOnce(&ichor_tls_once, ichor_tls_init_cb, NULL, NULL);
#else
    (void)pthread_once(&ichor_tls_once, ichor_tls_load_once);
#endif
    return ichor_tls_api.available;
}

static int ichor_tls_server_alpn_cb(
    ichor_ossl_ssl* ssl,
    const unsigned char** out,
    unsigned char* outlen,
    const unsigned char* in,
    unsigned int inlen,
    void* arg
) {
    (void)ssl;
    ichor_tls_ctx_t* w = (ichor_tls_ctx_t*)arg;
    if (!w || !ichor_tls_api.ssl_select_next_proto) {
        return ICHOR_SSL_TLSEXT_ERR_NOACK;
    }
    ichor_tls_ctx_alpn_lock(w);
    ichor_tls_alpn_buf_t* buf = w->alpn_buf;
    ichor_tls_alpn_buf_retain(buf);
    ichor_tls_ctx_alpn_unlock(w);

    if (!buf || !buf->data || buf->len == 0) {
        ichor_tls_alpn_buf_release(buf);
        return ICHOR_SSL_TLSEXT_ERR_NOACK;
    }
    unsigned char* selected = NULL;
    unsigned char selected_len = 0;
    int rc = ichor_tls_api.ssl_select_next_proto(
        &selected,
        &selected_len,
        buf->data,
        buf->len,
        in,
        inlen
    );
    const unsigned char* client_match = NULL;
    if (rc == ICHOR_OPENSSL_NPN_NEGOTIATED && selected && selected_len > 0) {
        /* Return a slice of OpenSSL's `in` buffer so `*out` stays valid
         * after releasing our snapshot of `buf`. */
        unsigned int pos = 0;
        while (pos < inlen) {
            unsigned char plen = in[pos];
            pos += 1;
            if (plen > inlen - pos) break;
            if (plen == selected_len && memcmp(in + pos, selected, plen) == 0) {
                client_match = in + pos;
                break;
            }
            pos += plen;
        }
    }
    ichor_tls_alpn_buf_release(buf);
    if (client_match) {
        *out = client_match;
        *outlen = selected_len;
        return ICHOR_SSL_TLSEXT_ERR_OK;
    }
    return ICHOR_SSL_TLSEXT_ERR_NOACK;
}

static int ichor_tls_encode_alpn_wire(
    const char* csv,
    int64_t csv_len,
    unsigned char** out_buf,
    unsigned int* out_len
) {
    if (!csv || csv_len <= 0) return -EINVAL;
    unsigned char* buf = (unsigned char*)malloc((size_t)csv_len + 2);
    if (!buf) return -ENOMEM;
    size_t wpos = 0;
    int64_t i = 0;
    while (i < csv_len) {
        while (i < csv_len && (csv[i] == ',' || csv[i] == ' ')) i++;
        int64_t start = i;
        while (i < csv_len && csv[i] != ',') i++;
        int64_t end = i;
        while (end > start && csv[end - 1] == ' ') end--;
        int64_t plen = end - start;
        if (plen <= 0) continue;
        if (plen > 255) {
            free(buf);
            return -EINVAL;
        }
        buf[wpos++] = (unsigned char)plen;
        memcpy(buf + wpos, csv + start, (size_t)plen);
        wpos += (size_t)plen;
    }
    if (wpos == 0) {
        free(buf);
        return -EINVAL;
    }
    *out_buf = buf;
    *out_len = (unsigned int)wpos;
    return 0;
}

/* Generational handle tables for TLS contexts and sessions (mirrors ichor_sq_conns). */
#define ICHOR_TLS_HANDLE_SESS_TAG 0x80000000u
#define ICHOR_TLS_HANDLE_IDX_MASK 0x7FFFFFFFu

typedef struct {
    ichor_tls_ctx_t* w;
    uint32_t gen;
    uint32_t active_ops;
    int in_use;
    int closing;
} ichor_tls_ctx_slot_t;

typedef struct {
    ichor_tls_session_t* s;
    uint32_t gen;
    uint32_t active_ops;
    int in_use;
    int closing;
} ichor_tls_sess_slot_t;

#ifdef _WIN32
static SRWLOCK ichor_tls_table_lock = SRWLOCK_INIT;
static inline void ichor_tls_lock(void) { AcquireSRWLockExclusive(&ichor_tls_table_lock); }
static inline void ichor_tls_unlock(void) { ReleaseSRWLockExclusive(&ichor_tls_table_lock); }
#else
static pthread_mutex_t ichor_tls_table_lock = PTHREAD_MUTEX_INITIALIZER;
static inline void ichor_tls_lock(void) { (void)pthread_mutex_lock(&ichor_tls_table_lock); }
static inline void ichor_tls_unlock(void) { (void)pthread_mutex_unlock(&ichor_tls_table_lock); }
#endif

static ichor_tls_ctx_slot_t* ichor_tls_ctxs = NULL;
static uint32_t ichor_tls_ctx_cap = 0;

static ichor_tls_sess_slot_t* ichor_tls_sessions = NULL;
static uint32_t ichor_tls_sess_cap = 0;

static inline uint32_t ichor_tls_next_gen(uint32_t gen) {
    gen++;
    if (gen == 0u) gen = 1u;
    return gen;
}

static inline uint64_t ichor_tls_make_ctx_handle(uint32_t idx, uint32_t gen) {
    return ((uint64_t)gen << 32) | (uint64_t)(idx + 1u);
}

static inline uint64_t ichor_tls_make_sess_handle(uint32_t idx, uint32_t gen) {
    return ((uint64_t)gen << 32) | (uint64_t)((idx + 1u) | ICHOR_TLS_HANDLE_SESS_TAG);
}

static void ichor_tls_sess_destroy_obj(ichor_tls_session_t* s) {
    if (!s) return;
    if (s->ssl) {
        /* SSL_free also frees attached rbio and wbio */
        ichor_tls_api.ssl_free(s->ssl);
    }
    ichor_tls_ctx_t* w = s->ctx_wrapper;
#ifndef _WIN32
    (void)pthread_mutex_destroy(&s->op_lock);
#endif
    free(s);
    ichor_tls_ctx_release(w);
}

static uint64_t ichor_tls_ctx_register(ichor_tls_ctx_t* w) {
    if (!w) return 0;
    ichor_tls_lock();
    for (uint32_t i = 0; i < ichor_tls_ctx_cap; i++) {
        if (!ichor_tls_ctxs[i].in_use && ichor_tls_ctxs[i].active_ops == 0u) {
            if (ichor_tls_ctxs[i].gen == 0u) ichor_tls_ctxs[i].gen = 1u;
            ichor_tls_ctxs[i].w = w;
            ichor_tls_ctxs[i].in_use = 1;
            ichor_tls_ctxs[i].closing = 0;
            uint64_t h = ichor_tls_make_ctx_handle(i, ichor_tls_ctxs[i].gen);
            ichor_tls_unlock();
            return h;
        }
    }
    uint32_t new_cap = (ichor_tls_ctx_cap == 0u) ? 16u : (ichor_tls_ctx_cap * 2u);
    if (new_cap <= ichor_tls_ctx_cap || new_cap >= ICHOR_TLS_HANDLE_IDX_MASK) {
        ichor_tls_unlock();
        return 0;
    }
    ichor_tls_ctx_slot_t* grown = (ichor_tls_ctx_slot_t*)realloc(
        ichor_tls_ctxs, (size_t)new_cap * sizeof(ichor_tls_ctx_slot_t)
    );
    if (!grown) {
        ichor_tls_unlock();
        return 0;
    }
    memset(grown + ichor_tls_ctx_cap, 0, (size_t)(new_cap - ichor_tls_ctx_cap) * sizeof(ichor_tls_ctx_slot_t));
    uint32_t idx = ichor_tls_ctx_cap;
    ichor_tls_ctxs = grown;
    ichor_tls_ctx_cap = new_cap;
    ichor_tls_ctxs[idx].gen = 1u;
    ichor_tls_ctxs[idx].w = w;
    ichor_tls_ctxs[idx].active_ops = 0u;
    ichor_tls_ctxs[idx].in_use = 1;
    ichor_tls_ctxs[idx].closing = 0;
    uint64_t h = ichor_tls_make_ctx_handle(idx, ichor_tls_ctxs[idx].gen);
    ichor_tls_unlock();
    return h;
}

static int ichor_tls_ctx_acquire(uint64_t handle, uint32_t* out_idx, ichor_tls_ctx_t** out_w) {
    if (handle == 0u) return 0;
    uint32_t low = (uint32_t)(handle & 0xFFFFFFFFu);
    if ((low & ICHOR_TLS_HANDLE_SESS_TAG) != 0u) return 0;
    uint32_t raw_idx = low & ICHOR_TLS_HANDLE_IDX_MASK;
    uint32_t gen = (uint32_t)(handle >> 32);
    if (raw_idx == 0u || gen == 0u) return 0;
    uint32_t idx = raw_idx - 1u;

    ichor_tls_lock();
    if (idx < ichor_tls_ctx_cap &&
        ichor_tls_ctxs[idx].in_use &&
        !ichor_tls_ctxs[idx].closing &&
        ichor_tls_ctxs[idx].gen == gen &&
        ichor_tls_ctxs[idx].w != NULL) {
        ichor_tls_ctxs[idx].active_ops++;
        *out_idx = idx;
        *out_w = ichor_tls_ctxs[idx].w;
        ichor_tls_unlock();
        return 1;
    }
    ichor_tls_unlock();
    return 0;
}

static void ichor_tls_ctx_release_slot(uint32_t ctx_idx) {
    ichor_tls_ctx_t* w_to_release = NULL;
    ichor_tls_lock();
    if (ctx_idx < ichor_tls_ctx_cap) {
        ichor_tls_ctx_slot_t* slot = &ichor_tls_ctxs[ctx_idx];
        if (slot->active_ops > 0u) slot->active_ops--;
        if (slot->closing && slot->active_ops == 0u && slot->in_use) {
            w_to_release = slot->w;
            slot->w = NULL;
            slot->in_use = 0;
            slot->closing = 0;
            slot->gen = ichor_tls_next_gen(slot->gen);
        }
    }
    ichor_tls_unlock();
    if (w_to_release) {
        ichor_tls_ctx_release(w_to_release);
    }
}

static uint64_t ichor_tls_sess_register(ichor_tls_session_t* s) {
    if (!s) return 0;
    ichor_tls_lock();
    for (uint32_t i = 0; i < ichor_tls_sess_cap; i++) {
        if (!ichor_tls_sessions[i].in_use && ichor_tls_sessions[i].active_ops == 0u) {
            if (ichor_tls_sessions[i].gen == 0u) ichor_tls_sessions[i].gen = 1u;
            ichor_tls_sessions[i].s = s;
            ichor_tls_sessions[i].in_use = 1;
            ichor_tls_sessions[i].closing = 0;
            uint64_t h = ichor_tls_make_sess_handle(i, ichor_tls_sessions[i].gen);
            ichor_tls_unlock();
            return h;
        }
    }
    uint32_t new_cap = (ichor_tls_sess_cap == 0u) ? 32u : (ichor_tls_sess_cap * 2u);
    if (new_cap <= ichor_tls_sess_cap || new_cap >= ICHOR_TLS_HANDLE_IDX_MASK) {
        ichor_tls_unlock();
        return 0;
    }
    ichor_tls_sess_slot_t* grown = (ichor_tls_sess_slot_t*)realloc(
        ichor_tls_sessions, (size_t)new_cap * sizeof(ichor_tls_sess_slot_t)
    );
    if (!grown) {
        ichor_tls_unlock();
        return 0;
    }
    memset(grown + ichor_tls_sess_cap, 0, (size_t)(new_cap - ichor_tls_sess_cap) * sizeof(ichor_tls_sess_slot_t));
    uint32_t idx = ichor_tls_sess_cap;
    ichor_tls_sessions = grown;
    ichor_tls_sess_cap = new_cap;
    ichor_tls_sessions[idx].gen = 1u;
    ichor_tls_sessions[idx].s = s;
    ichor_tls_sessions[idx].active_ops = 0u;
    ichor_tls_sessions[idx].in_use = 1;
    ichor_tls_sessions[idx].closing = 0;
    uint64_t h = ichor_tls_make_sess_handle(idx, ichor_tls_sessions[idx].gen);
    ichor_tls_unlock();
    return h;
}

static int ichor_tls_sess_acquire(uint64_t handle, uint32_t* out_idx, ichor_tls_session_t** out_s) {
    if (handle == 0u) return 0;
    uint32_t low = (uint32_t)(handle & 0xFFFFFFFFu);
    if ((low & ICHOR_TLS_HANDLE_SESS_TAG) == 0u) return 0;
    uint32_t raw_idx = low & ICHOR_TLS_HANDLE_IDX_MASK;
    uint32_t gen = (uint32_t)(handle >> 32);
    if (raw_idx == 0u || gen == 0u) return 0;
    uint32_t idx = raw_idx - 1u;

    ichor_tls_lock();
    if (idx < ichor_tls_sess_cap &&
        ichor_tls_sessions[idx].in_use &&
        !ichor_tls_sessions[idx].closing &&
        ichor_tls_sessions[idx].gen == gen &&
        ichor_tls_sessions[idx].s != NULL) {
        ichor_tls_sessions[idx].active_ops++;
        *out_idx = idx;
        *out_s = ichor_tls_sessions[idx].s;
        ichor_tls_unlock();
        return 1;
    }
    ichor_tls_unlock();
    return 0;
}

static void ichor_tls_sess_release_slot(uint32_t sess_idx) {
    ichor_tls_session_t* s_to_free = NULL;
    ichor_tls_lock();
    if (sess_idx < ichor_tls_sess_cap) {
        ichor_tls_sess_slot_t* slot = &ichor_tls_sessions[sess_idx];
        if (slot->active_ops > 0u) slot->active_ops--;
        if (slot->closing && slot->active_ops == 0u && slot->in_use) {
            s_to_free = slot->s;
            slot->s = NULL;
            slot->in_use = 0;
            slot->closing = 0;
            slot->gen = ichor_tls_next_gen(slot->gen);
        }
    }
    ichor_tls_unlock();
    if (s_to_free) {
        ichor_tls_sess_destroy_obj(s_to_free);
    }
}

static int ichor_tls_is_ip_literal(const char* host) {
    if (!host || host[0] == '\0') return 0;
    struct in_addr v4;
    if (inet_pton(AF_INET, host, &v4) == 1) return 1;
    struct in6_addr v6;
    if (inet_pton(AF_INET6, host, &v6) == 1) return 1;
    return 0;
}

bool ichor_eco_tls_is_available(void) {
    return ichor_tls_ensure_loaded() != 0;
}

uint64_t ichor_eco_tls_ctx_new(int64_t is_server) {
    if (!ichor_tls_ensure_loaded()) return 0;
    const ichor_ossl_ssl_method* method = is_server
        ? ichor_tls_api.tls_server_method()
        : ichor_tls_api.tls_client_method();
    if (!method) return 0;
    ichor_ossl_ssl_ctx* ctx = ichor_tls_api.ssl_ctx_new(method);
    if (!ctx) return 0;
    /* Enforce minimum TLS 1.2 */
    (void)ichor_tls_api.ssl_ctx_ctrl(ctx, ICHOR_SSL_CTRL_SET_MIN_PROTO_VERSION, ICHOR_TLS1_2_VERSION, NULL);
    ichor_tls_ctx_t* w = (ichor_tls_ctx_t*)calloc(1, sizeof(ichor_tls_ctx_t));
    if (!w) {
        ichor_tls_api.ssl_ctx_free(ctx);
        return 0;
    }
#ifdef _WIN32
    w->verify_peer = 0;
    w->refcount = 1;
    InitializeSRWLock(&w->alpn_lock);
    InitializeSRWLock(&w->ctx_lock);
#else
    atomic_init(&w->verify_peer, 0);
    atomic_init(&w->refcount, 1);
    if (pthread_mutex_init(&w->alpn_lock, NULL) != 0) {
        free(w);
        ichor_tls_api.ssl_ctx_free(ctx);
        return 0;
    }
    if (pthread_rwlock_init(&w->ctx_lock, NULL) != 0) {
        (void)pthread_mutex_destroy(&w->alpn_lock);
        free(w);
        ichor_tls_api.ssl_ctx_free(ctx);
        return 0;
    }
#endif
    w->ctx = ctx;
    w->is_server = is_server ? 1 : 0;
    if (!w->is_server) {
        /* Default-secure: enable peer & hostname verification with system CA store */
        ichor_tls_ctx_set_verify_peer(w, 1);
        ichor_tls_api.ssl_ctx_set_verify(ctx, ICHOR_SSL_VERIFY_PEER, NULL);
        if (ichor_tls_api.ssl_ctx_set_default_verify_paths) {
            (void)ichor_tls_api.ssl_ctx_set_default_verify_paths(ctx);
        }
    } else {
        ichor_tls_ctx_set_verify_peer(w, 0);
        ichor_tls_api.ssl_ctx_set_verify(ctx, ICHOR_SSL_VERIFY_NONE, NULL);
        if (ichor_tls_api.ssl_ctx_set_alpn_select_cb) {
            ichor_tls_api.ssl_ctx_set_alpn_select_cb(ctx, ichor_tls_server_alpn_cb, w);
        }
    }
    uint64_t handle = ichor_tls_ctx_register(w);
    if (handle == 0u) {
        ichor_tls_ctx_release(w);
        return 0;
    }
    return handle;
}

int64_t ichor_eco_tls_ctx_free(uint64_t ctx_handle) {
    if (!ichor_tls_ensure_loaded() || ctx_handle == 0u) return -EINVAL;
    uint32_t low = (uint32_t)(ctx_handle & 0xFFFFFFFFu);
    if ((low & ICHOR_TLS_HANDLE_SESS_TAG) != 0u) return -EINVAL;
    uint32_t raw_idx = low & ICHOR_TLS_HANDLE_IDX_MASK;
    uint32_t gen = (uint32_t)(ctx_handle >> 32);
    if (raw_idx == 0u || gen == 0u) return -EINVAL;
    uint32_t idx = raw_idx - 1u;

    ichor_tls_ctx_t* w_to_release = NULL;
    ichor_tls_lock();
    if (idx >= ichor_tls_ctx_cap ||
        !ichor_tls_ctxs[idx].in_use ||
        ichor_tls_ctxs[idx].closing ||
        ichor_tls_ctxs[idx].gen != gen) {
        ichor_tls_unlock();
        return -EINVAL;
    }
    ichor_tls_ctxs[idx].closing = 1;
    if (ichor_tls_ctxs[idx].active_ops == 0u) {
        w_to_release = ichor_tls_ctxs[idx].w;
        ichor_tls_ctxs[idx].w = NULL;
        ichor_tls_ctxs[idx].in_use = 0;
        ichor_tls_ctxs[idx].closing = 0;
        ichor_tls_ctxs[idx].gen = ichor_tls_next_gen(ichor_tls_ctxs[idx].gen);
    }
    ichor_tls_unlock();
    if (w_to_release) {
        ichor_tls_ctx_release(w_to_release);
    }
    return 0;
}

int64_t ichor_eco_tls_ctx_set_verify(uint64_t ctx_handle, int64_t verify_peer) {
    if (!ichor_tls_ensure_loaded() || ctx_handle == 0u) return -EINVAL;
    uint32_t ctx_idx = 0;
    ichor_tls_ctx_t* w = NULL;
    if (!ichor_tls_ctx_acquire(ctx_handle, &ctx_idx, &w)) return -EINVAL;
    int flag = verify_peer ? 1 : 0;
    ichor_tls_ctx_wrlock(w);
    ichor_tls_ctx_set_verify_peer(w, flag);
    ichor_tls_api.ssl_ctx_set_verify(
        w->ctx,
        flag ? ICHOR_SSL_VERIFY_PEER : ICHOR_SSL_VERIFY_NONE,
        NULL
    );
    ichor_tls_ctx_wrunlock(w);
    ichor_tls_ctx_release_slot(ctx_idx);
    return 0;
}

int64_t ichor_eco_tls_ctx_load_ca_file(uint64_t ctx_handle, uint64_t path_ptr, int64_t path_len) {
    if (!ichor_tls_ensure_loaded() || ctx_handle == 0u || path_ptr == 0 || path_len <= 0 || path_len >= 4096) {
        return -EINVAL;
    }
    if (!ichor_tls_api.ssl_ctx_load_verify_locations) return -ENOSYS;
    uint32_t ctx_idx = 0;
    ichor_tls_ctx_t* w = NULL;
    if (!ichor_tls_ctx_acquire(ctx_handle, &ctx_idx, &w)) return -EINVAL;
    char path_buf[4096];
    memcpy(path_buf, (const void*)(uintptr_t)path_ptr, (size_t)path_len);
    path_buf[path_len] = '\0';
    ichor_tls_ctx_wrlock(w);
    int64_t rc = ichor_tls_api.ssl_ctx_load_verify_locations(w->ctx, path_buf, NULL) == 1 ? 0 : -1;
    ichor_tls_ctx_wrunlock(w);
    ichor_tls_ctx_release_slot(ctx_idx);
    return rc;
}

int64_t ichor_eco_tls_ctx_load_ca_pem(uint64_t ctx_handle, uint64_t pem_ptr, int64_t pem_len) {
    if (!ichor_tls_ensure_loaded() || ctx_handle == 0u || pem_ptr == 0 || pem_len <= 0 || pem_len > INT_MAX) {
        return -EINVAL;
    }
    if (!ichor_tls_api.bio_new_mem_buf || !ichor_tls_api.pem_read_bio_x509 ||
        !ichor_tls_api.ssl_ctx_get_cert_store || !ichor_tls_api.x509_store_add_cert ||
        !ichor_tls_api.x509_free) {
        return -ENOSYS;
    }
    uint32_t ctx_idx = 0;
    ichor_tls_ctx_t* w = NULL;
    if (!ichor_tls_ctx_acquire(ctx_handle, &ctx_idx, &w)) return -EINVAL;
    ichor_tls_ctx_wrlock(w);
    ichor_ossl_x509_store* store = ichor_tls_api.ssl_ctx_get_cert_store(w->ctx);
    if (!store) {
        ichor_tls_ctx_wrunlock(w);
        ichor_tls_ctx_release_slot(ctx_idx);
        return -1;
    }
    ichor_ossl_bio* bio = ichor_tls_api.bio_new_mem_buf((const void*)(uintptr_t)pem_ptr, (int)pem_len);
    if (!bio) {
        ichor_tls_ctx_wrunlock(w);
        ichor_tls_ctx_release_slot(ctx_idx);
        return -ENOMEM;
    }
    int added = 0;
    while (1) {
        ichor_ossl_x509* cert = ichor_tls_api.pem_read_bio_x509(bio, NULL, NULL, NULL);
        if (!cert) break;
        if (ichor_tls_api.x509_store_add_cert(store, cert) == 1) {
            added++;
        }
        ichor_tls_api.x509_free(cert);
    }
    ichor_tls_api.bio_free(bio);
    ichor_tls_ctx_wrunlock(w);
    ichor_tls_ctx_release_slot(ctx_idx);
    return added > 0 ? 0 : -1;
}

int64_t ichor_eco_tls_ctx_load_cert_key_file(
    uint64_t ctx_handle,
    uint64_t cert_ptr,
    int64_t cert_len,
    uint64_t key_ptr,
    int64_t key_len
) {
    if (!ichor_tls_ensure_loaded() || ctx_handle == 0u ||
        cert_ptr == 0 || cert_len <= 0 || cert_len >= 4096 ||
        key_ptr == 0 || key_len <= 0 || key_len >= 4096) {
        return -EINVAL;
    }
    if ((!ichor_tls_api.ssl_ctx_use_cert_chain_file && !ichor_tls_api.ssl_ctx_use_cert_file) ||
        !ichor_tls_api.ssl_ctx_use_key_file) {
        return -ENOSYS;
    }
    uint32_t ctx_idx = 0;
    ichor_tls_ctx_t* w = NULL;
    if (!ichor_tls_ctx_acquire(ctx_handle, &ctx_idx, &w)) return -EINVAL;
    char cert_buf[4096];
    char key_buf[4096];
    memcpy(cert_buf, (const void*)(uintptr_t)cert_ptr, (size_t)cert_len);
    cert_buf[cert_len] = '\0';
    memcpy(key_buf, (const void*)(uintptr_t)key_ptr, (size_t)key_len);
    key_buf[key_len] = '\0';
    ichor_tls_ctx_wrlock(w);
    int cert_rc = ichor_tls_api.ssl_ctx_use_cert_chain_file
        ? ichor_tls_api.ssl_ctx_use_cert_chain_file(w->ctx, cert_buf)
        : ichor_tls_api.ssl_ctx_use_cert_file(w->ctx, cert_buf, ICHOR_SSL_FILETYPE_PEM);
    int64_t rc = 0;
    if (cert_rc != 1) {
        rc = -1;
    } else if (ichor_tls_api.ssl_ctx_use_key_file(w->ctx, key_buf, ICHOR_SSL_FILETYPE_PEM) != 1) {
        rc = -2;
    } else if (ichor_tls_api.ssl_ctx_check_key && ichor_tls_api.ssl_ctx_check_key(w->ctx) != 1) {
        rc = -3;
    }
    ichor_tls_ctx_wrunlock(w);
    ichor_tls_ctx_release_slot(ctx_idx);
    return rc;
}

int64_t ichor_eco_tls_ctx_load_cert_key_pem(
    uint64_t ctx_handle,
    uint64_t cert_ptr,
    int64_t cert_len,
    uint64_t key_ptr,
    int64_t key_len
) {
    if (!ichor_tls_ensure_loaded() || ctx_handle == 0u ||
        cert_ptr == 0 || cert_len <= 0 || cert_len > INT_MAX ||
        key_ptr == 0 || key_len <= 0 || key_len > INT_MAX) {
        return -EINVAL;
    }
    if (!ichor_tls_api.bio_new_mem_buf || !ichor_tls_api.pem_read_bio_x509 ||
        !ichor_tls_api.pem_read_bio_pkey || !ichor_tls_api.ssl_ctx_use_cert ||
        !ichor_tls_api.ssl_ctx_use_key || !ichor_tls_api.x509_free ||
        !ichor_tls_api.evp_pkey_free) {
        return -ENOSYS;
    }
    uint32_t ctx_idx = 0;
    ichor_tls_ctx_t* w = NULL;
    if (!ichor_tls_ctx_acquire(ctx_handle, &ctx_idx, &w)) return -EINVAL;
    ichor_tls_ctx_wrlock(w);
    ichor_ossl_bio* cbio = ichor_tls_api.bio_new_mem_buf((const void*)(uintptr_t)cert_ptr, (int)cert_len);
    if (!cbio) {
        ichor_tls_ctx_wrunlock(w);
        ichor_tls_ctx_release_slot(ctx_idx);
        return -ENOMEM;
    }
    ichor_ossl_x509* cert = ichor_tls_api.pem_read_bio_x509(cbio, NULL, NULL, NULL);
    if (!cert) {
        ichor_tls_api.bio_free(cbio);
        ichor_tls_ctx_wrunlock(w);
        ichor_tls_ctx_release_slot(ctx_idx);
        return -1;
    }
    int crc = ichor_tls_api.ssl_ctx_use_cert(w->ctx, cert);
    ichor_tls_api.x509_free(cert);
    if (crc != 1) {
        ichor_tls_api.bio_free(cbio);
        ichor_tls_ctx_wrunlock(w);
        ichor_tls_ctx_release_slot(ctx_idx);
        return -1;
    }
    (void)ichor_tls_api.ssl_ctx_ctrl(w->ctx, ICHOR_SSL_CTRL_CLEAR_EXTRA_CHAIN_CERTS, 0, NULL);
    while (1) {
        ichor_ossl_x509* ca = ichor_tls_api.pem_read_bio_x509(cbio, NULL, NULL, NULL);
        if (!ca) break;
        if (ichor_tls_api.ssl_ctx_ctrl(w->ctx, ICHOR_SSL_CTRL_EXTRA_CHAIN_CERT, 0, ca) != 1) {
            ichor_tls_api.x509_free(ca);
            ichor_tls_api.bio_free(cbio);
            ichor_tls_ctx_wrunlock(w);
            ichor_tls_ctx_release_slot(ctx_idx);
            return -1;
        }
    }
    if (ichor_tls_api.err_clear_error) {
        ichor_tls_api.err_clear_error();
    }
    ichor_tls_api.bio_free(cbio);

    ichor_ossl_bio* kbio = ichor_tls_api.bio_new_mem_buf((const void*)(uintptr_t)key_ptr, (int)key_len);
    if (!kbio) {
        ichor_tls_ctx_wrunlock(w);
        ichor_tls_ctx_release_slot(ctx_idx);
        return -ENOMEM;
    }
    ichor_ossl_evp_pkey* pkey = ichor_tls_api.pem_read_bio_pkey(kbio, NULL, NULL, NULL);
    ichor_tls_api.bio_free(kbio);
    if (!pkey) {
        ichor_tls_ctx_wrunlock(w);
        ichor_tls_ctx_release_slot(ctx_idx);
        return -2;
    }
    int krc = ichor_tls_api.ssl_ctx_use_key(w->ctx, pkey);
    ichor_tls_api.evp_pkey_free(pkey);
    if (krc != 1) {
        ichor_tls_ctx_wrunlock(w);
        ichor_tls_ctx_release_slot(ctx_idx);
        return -2;
    }

    int64_t rc = 0;
    if (ichor_tls_api.ssl_ctx_check_key && ichor_tls_api.ssl_ctx_check_key(w->ctx) != 1) {
        rc = -3;
    }
    ichor_tls_ctx_wrunlock(w);
    ichor_tls_ctx_release_slot(ctx_idx);
    return rc;
}

int64_t ichor_eco_tls_ctx_set_alpn(uint64_t ctx_handle, uint64_t protos_ptr, int64_t protos_len) {
    if (!ichor_tls_ensure_loaded() || ctx_handle == 0u || protos_ptr == 0 || protos_len <= 0) {
        return -EINVAL;
    }
    uint32_t ctx_idx = 0;
    ichor_tls_ctx_t* w = NULL;
    if (!ichor_tls_ctx_acquire(ctx_handle, &ctx_idx, &w)) return -EINVAL;
    unsigned char* wire = NULL;
    unsigned int wire_len = 0;
    int rc = ichor_tls_encode_alpn_wire((const char*)(uintptr_t)protos_ptr, protos_len, &wire, &wire_len);
    if (rc != 0) {
        ichor_tls_ctx_release_slot(ctx_idx);
        return (int64_t)rc;
    }
    int64_t out_rc = 0;
    ichor_tls_alpn_buf_t* old_buf = NULL;
    ichor_tls_ctx_wrlock(w);
    if (w->is_server) {
        if (!ichor_tls_api.ssl_ctx_set_alpn_select_cb) {
            free(wire);
            out_rc = -ENOSYS;
        } else {
            ichor_tls_alpn_buf_t* next_buf = ichor_tls_alpn_buf_new(wire, wire_len);
            if (!next_buf) {
                free(wire);
                out_rc = -ENOMEM;
            } else {
                ichor_tls_ctx_alpn_lock(w);
                old_buf = w->alpn_buf;
                w->alpn_buf = next_buf;
                ichor_tls_ctx_alpn_unlock(w);
                out_rc = 0;
            }
        }
    } else {
        if (!ichor_tls_api.ssl_ctx_set_alpn_protos) {
            free(wire);
            out_rc = -ENOSYS;
        } else {
            int prc = ichor_tls_api.ssl_ctx_set_alpn_protos(w->ctx, wire, wire_len);
            free(wire);
            out_rc = prc == 0 ? 0 : -1;
        }
    }
    ichor_tls_ctx_wrunlock(w);
    ichor_tls_alpn_buf_release(old_buf);
    ichor_tls_ctx_release_slot(ctx_idx);
    return out_rc;
}

uint64_t ichor_eco_tls_session_new(uint64_t ctx_handle, int64_t is_server, uint64_t sni_ptr, int64_t sni_len) {
    if (!ichor_tls_ensure_loaded() || ctx_handle == 0u) return 0;
    uint32_t ctx_idx = 0;
    ichor_tls_ctx_t* w = NULL;
    if (!ichor_tls_ctx_acquire(ctx_handle, &ctx_idx, &w)) return 0;
    ichor_tls_ctx_retain(w);
    ichor_tls_ctx_rdlock(w);
    ichor_ossl_ssl* ssl = ichor_tls_api.ssl_new(w->ctx);
    int verify_peer = is_server ? 0 : ichor_tls_ctx_get_verify_peer(w);
    ichor_tls_ctx_rdunlock(w);
    ichor_tls_ctx_release_slot(ctx_idx);
    if (!ssl) {
        ichor_tls_ctx_release(w);
        return 0;
    }
    const ichor_ossl_bio_method* bm = ichor_tls_api.bio_s_mem();
    ichor_ossl_bio* rbio = ichor_tls_api.bio_new(bm);
    ichor_ossl_bio* wbio = ichor_tls_api.bio_new(bm);
    if (!rbio || !wbio) {
        if (rbio) ichor_tls_api.bio_free(rbio);
        if (wbio) ichor_tls_api.bio_free(wbio);
        ichor_tls_api.ssl_free(ssl);
        ichor_tls_ctx_release(w);
        return 0;
    }
    /* Return -1 (retry/WANT_READ) when memory BIO is empty instead of EOF */
    (void)ichor_tls_api.bio_ctrl(rbio, ICHOR_BIO_C_SET_BUF_MEM_EOF_RETURN, -1, NULL);
    (void)ichor_tls_api.bio_ctrl(wbio, ICHOR_BIO_C_SET_BUF_MEM_EOF_RETURN, -1, NULL);
    ichor_tls_api.ssl_set_bio(ssl, rbio, wbio);

    if (is_server) {
        ichor_tls_api.ssl_set_accept_state(ssl);
    } else {
        ichor_tls_api.ssl_set_connect_state(ssl);
        int has_name = (sni_ptr != 0 && sni_len > 0);
        if (verify_peer) {
            if (!has_name || sni_len > 255) {
                ichor_tls_api.ssl_free(ssl);
                ichor_tls_ctx_release(w);
                return 0;
            }
        } else if (sni_len < 0 || sni_len > 255 || (sni_len > 0 && sni_ptr == 0)) {
            ichor_tls_api.ssl_free(ssl);
            ichor_tls_ctx_release(w);
            return 0;
        }
        if (has_name) {
            char sni_buf[256];
            memcpy(sni_buf, (const void*)(uintptr_t)sni_ptr, (size_t)sni_len);
            sni_buf[sni_len] = '\0';
            if (memchr(sni_buf, '\0', (size_t)sni_len) != NULL) {
                ichor_tls_api.ssl_free(ssl);
                ichor_tls_ctx_release(w);
                return 0;
            }
            const char* ip_str = NULL;
            char unbracketed[256];
            if (ichor_tls_is_ip_literal(sni_buf)) {
                ip_str = sni_buf;
            } else if (sni_len >= 3 && sni_buf[0] == '[' && sni_buf[sni_len - 1] == ']') {
                memcpy(unbracketed, sni_buf + 1, (size_t)(sni_len - 2));
                unbracketed[sni_len - 2] = '\0';
                struct in6_addr v6;
                if (inet_pton(AF_INET6, unbracketed, &v6) == 1) {
                    ip_str = unbracketed;
                }
            }
            if (ip_str != NULL) {
                /* RFC 6066 §3: literal IPv4/IPv6 addresses MUST NOT be sent in SNI. */
                if (verify_peer) {
                    if (!ichor_tls_api.ssl_get0_param || !ichor_tls_api.x509_verify_param_set1_ip_asc) {
                        ichor_tls_api.ssl_free(ssl);
                        ichor_tls_ctx_release(w);
                        return 0;
                    }
                    ichor_ossl_x509_verify_param* param = ichor_tls_api.ssl_get0_param(ssl);
                    if (!param || ichor_tls_api.x509_verify_param_set1_ip_asc(param, ip_str) != 1) {
                        ichor_tls_api.ssl_free(ssl);
                        ichor_tls_ctx_release(w);
                        return 0;
                    }
                }
            } else {
                if (ichor_tls_api.ssl_ctrl(
                        ssl,
                        ICHOR_SSL_CTRL_SET_TLSEXT_HOSTNAME,
                        ICHOR_TLSEXT_NAMETYPE_HOST_NAME,
                        sni_buf
                    ) != 1) {
                    ichor_tls_api.ssl_free(ssl);
                    ichor_tls_ctx_release(w);
                    return 0;
                }
                if (verify_peer) {
                    if (!ichor_tls_api.ssl_set1_host ||
                        ichor_tls_api.ssl_set1_host(ssl, sni_buf) != 1) {
                        ichor_tls_api.ssl_free(ssl);
                        ichor_tls_ctx_release(w);
                        return 0;
                    }
                }
            }
        }
    }

    ichor_tls_session_t* s = (ichor_tls_session_t*)calloc(1, sizeof(ichor_tls_session_t));
    if (!s) {
        ichor_tls_api.ssl_free(ssl);
        ichor_tls_ctx_release(w);
        return 0;
    }
#ifdef _WIN32
    InitializeSRWLock(&s->op_lock);
#else
    if (pthread_mutex_init(&s->op_lock, NULL) != 0) {
        free(s);
        ichor_tls_api.ssl_free(ssl);
        ichor_tls_ctx_release(w);
        return 0;
    }
#endif
    s->ssl = ssl;
    s->rbio = rbio;
    s->wbio = wbio;
    s->ctx_wrapper = w;
    s->is_server = is_server ? 1 : 0;
    uint64_t handle = ichor_tls_sess_register(s);
    if (handle == 0u) {
        ichor_tls_sess_destroy_obj(s);
        return 0;
    }
    return handle;
}

int64_t ichor_eco_tls_session_free(uint64_t sess_handle) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u) return -EINVAL;
    uint32_t low = (uint32_t)(sess_handle & 0xFFFFFFFFu);
    if ((low & ICHOR_TLS_HANDLE_SESS_TAG) == 0u) return -EINVAL;
    uint32_t raw_idx = low & ICHOR_TLS_HANDLE_IDX_MASK;
    uint32_t gen = (uint32_t)(sess_handle >> 32);
    if (raw_idx == 0u || gen == 0u) return -EINVAL;
    uint32_t idx = raw_idx - 1u;

    ichor_tls_session_t* s_to_free = NULL;
    ichor_tls_lock();
    if (idx >= ichor_tls_sess_cap ||
        !ichor_tls_sessions[idx].in_use ||
        ichor_tls_sessions[idx].closing ||
        ichor_tls_sessions[idx].gen != gen) {
        ichor_tls_unlock();
        return -EINVAL;
    }
    ichor_tls_sessions[idx].closing = 1;
    if (ichor_tls_sessions[idx].active_ops == 0u) {
        s_to_free = ichor_tls_sessions[idx].s;
        ichor_tls_sessions[idx].s = NULL;
        ichor_tls_sessions[idx].in_use = 0;
        ichor_tls_sessions[idx].closing = 0;
        ichor_tls_sessions[idx].gen = ichor_tls_next_gen(ichor_tls_sessions[idx].gen);
    }
    ichor_tls_unlock();
    if (s_to_free) {
        ichor_tls_sess_destroy_obj(s_to_free);
    }
    return 0;
}

static void ichor_tls_clear_thread_errors(void) {
    if (ichor_tls_api.err_clear_error) {
        ichor_tls_api.err_clear_error();
    }
}

int64_t ichor_eco_tls_handshake(uint64_t sess_handle) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u) return -EINVAL;
    uint32_t sess_idx = 0;
    ichor_tls_session_t* s = NULL;
    if (!ichor_tls_sess_acquire(sess_handle, &sess_idx, &s)) return -EINVAL;
    ichor_tls_sess_op_lock(s);
    /* OpenSSL requires an empty thread-local error queue before calling
     * SSL_get_error(); otherwise stale errors from earlier failed TLS calls on
     * the same async worker thread cause SSL_get_error() to return SSL_ERROR_SSL. */
    ichor_tls_clear_thread_errors();
    int rc = ichor_tls_api.ssl_do_handshake(s->ssl);
    int64_t out_rc = -3;
    if (rc == 1) {
        out_rc = 0;
    } else {
        int err = ichor_tls_api.ssl_get_error(s->ssl, rc);
        if (err == ICHOR_SSL_ERROR_WANT_READ) {
            out_rc = 1;
        } else if (err == ICHOR_SSL_ERROR_WANT_WRITE) {
            out_rc = 2;
        } else if (ichor_tls_api.ssl_get_verify_result) {
            long vr = ichor_tls_api.ssl_get_verify_result(s->ssl);
            if (vr != 0) out_rc = -2; /* X.509 certificate verification failed */
        }
        ichor_tls_clear_thread_errors();
    }
    ichor_tls_sess_op_unlock(s);
    ichor_tls_sess_release_slot(sess_idx);
    return out_rc;
}

int64_t ichor_eco_tls_read(uint64_t sess_handle, uint64_t dst_ptr, int64_t dst_cap) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u || dst_ptr == 0 || dst_cap <= 0) return -EINVAL;
    uint32_t sess_idx = 0;
    ichor_tls_session_t* s = NULL;
    if (!ichor_tls_sess_acquire(sess_handle, &sess_idx, &s)) return -EINVAL;
    int cap = dst_cap > 2147483647 ? 2147483647 : (int)dst_cap;
    ichor_tls_sess_op_lock(s);
    ichor_tls_clear_thread_errors();
    int n = ichor_tls_api.ssl_read(s->ssl, (void*)(uintptr_t)dst_ptr, cap);
    int64_t out_rc = -5;
    if (n > 0) {
        out_rc = (int64_t)n;
    } else {
        int err = ichor_tls_api.ssl_get_error(s->ssl, n);
        if (err == ICHOR_SSL_ERROR_ZERO_RETURN) out_rc = 0;
        else if (err == ICHOR_SSL_ERROR_WANT_READ) out_rc = -11;
        else if (err == ICHOR_SSL_ERROR_WANT_WRITE) out_rc = -12;
        ichor_tls_clear_thread_errors();
    }
    ichor_tls_sess_op_unlock(s);
    ichor_tls_sess_release_slot(sess_idx);
    return out_rc;
}

int64_t ichor_eco_tls_write(uint64_t sess_handle, uint64_t src_ptr, int64_t src_len) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u) return -EINVAL;
    if (src_ptr == 0 || src_len <= 0) return 0;
    uint32_t sess_idx = 0;
    ichor_tls_session_t* s = NULL;
    if (!ichor_tls_sess_acquire(sess_handle, &sess_idx, &s)) return -EINVAL;
    int len = src_len > 2147483647 ? 2147483647 : (int)src_len;
    ichor_tls_sess_op_lock(s);
    ichor_tls_clear_thread_errors();
    int n = ichor_tls_api.ssl_write(s->ssl, (const void*)(uintptr_t)src_ptr, len);
    int64_t out_rc = -5;
    if (n > 0) {
        out_rc = (int64_t)n;
    } else {
        int err = ichor_tls_api.ssl_get_error(s->ssl, n);
        if (err == ICHOR_SSL_ERROR_WANT_READ) out_rc = -11;
        else if (err == ICHOR_SSL_ERROR_WANT_WRITE) out_rc = -12;
        ichor_tls_clear_thread_errors();
    }
    ichor_tls_sess_op_unlock(s);
    ichor_tls_sess_release_slot(sess_idx);
    return out_rc;
}

int64_t ichor_eco_tls_shutdown(uint64_t sess_handle) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u) return -EINVAL;
    uint32_t sess_idx = 0;
    ichor_tls_session_t* s = NULL;
    if (!ichor_tls_sess_acquire(sess_handle, &sess_idx, &s)) return -EINVAL;
    ichor_tls_sess_op_lock(s);
    ichor_tls_clear_thread_errors();
    int rc = ichor_tls_api.ssl_shutdown(s->ssl);
    int64_t out_rc = -5;
    if (rc >= 0) {
        out_rc = 0;
    } else {
        int err = ichor_tls_api.ssl_get_error(s->ssl, rc);
        if (err == ICHOR_SSL_ERROR_WANT_READ) out_rc = 1;
        else if (err == ICHOR_SSL_ERROR_WANT_WRITE) out_rc = 2;
        ichor_tls_clear_thread_errors();
    }
    ichor_tls_sess_op_unlock(s);
    ichor_tls_sess_release_slot(sess_idx);
    return out_rc;
}

int64_t ichor_eco_tls_feed_cipher(uint64_t sess_handle, uint64_t src_ptr, int64_t src_len) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u) return -EINVAL;
    if (src_ptr == 0 || src_len <= 0) return 0;
    uint32_t sess_idx = 0;
    ichor_tls_session_t* s = NULL;
    if (!ichor_tls_sess_acquire(sess_handle, &sess_idx, &s)) return -EINVAL;
    int len = src_len > 2147483647 ? 2147483647 : (int)src_len;
    ichor_tls_sess_op_lock(s);
    int n = ichor_tls_api.bio_write(s->rbio, (const void*)(uintptr_t)src_ptr, len);
    ichor_tls_sess_op_unlock(s);
    ichor_tls_sess_release_slot(sess_idx);
    return n >= 0 ? (int64_t)n : -5;
}

int64_t ichor_eco_tls_drain_cipher(uint64_t sess_handle, uint64_t dst_ptr, int64_t dst_cap) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u || dst_ptr == 0 || dst_cap <= 0) return -EINVAL;
    uint32_t sess_idx = 0;
    ichor_tls_session_t* s = NULL;
    if (!ichor_tls_sess_acquire(sess_handle, &sess_idx, &s)) return -EINVAL;
    ichor_tls_sess_op_lock(s);
    long pending = ichor_tls_api.bio_ctrl(s->wbio, ICHOR_BIO_CTRL_PENDING, 0, NULL);
    int64_t out_rc = 0;
    if (pending > 0) {
        int cap = dst_cap > 2147483647 ? 2147483647 : (int)dst_cap;
        int n = ichor_tls_api.bio_read(s->wbio, (void*)(uintptr_t)dst_ptr, cap);
        if (n > 0) out_rc = (int64_t)n;
    }
    ichor_tls_sess_op_unlock(s);
    ichor_tls_sess_release_slot(sess_idx);
    return out_rc;
}

int64_t ichor_eco_tls_pending_cipher(uint64_t sess_handle) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u) return 0;
    uint32_t sess_idx = 0;
    ichor_tls_session_t* s = NULL;
    if (!ichor_tls_sess_acquire(sess_handle, &sess_idx, &s)) return 0;
    ichor_tls_sess_op_lock(s);
    long pending = ichor_tls_api.bio_ctrl(s->wbio, ICHOR_BIO_CTRL_PENDING, 0, NULL);
    ichor_tls_sess_op_unlock(s);
    ichor_tls_sess_release_slot(sess_idx);
    return pending > 0 ? (int64_t)pending : 0;
}

int64_t ichor_eco_tls_alpn_selected(uint64_t sess_handle, uint64_t dst_ptr, int64_t dst_cap) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u || dst_ptr == 0 || dst_cap <= 0) return -EINVAL;
    if (!ichor_tls_api.ssl_get0_alpn_selected) return 0;
    uint32_t sess_idx = 0;
    ichor_tls_session_t* s = NULL;
    if (!ichor_tls_sess_acquire(sess_handle, &sess_idx, &s)) return -EINVAL;
    const unsigned char* data = NULL;
    unsigned int len = 0;
    ichor_tls_sess_op_lock(s);
    ichor_tls_api.ssl_get0_alpn_selected(s->ssl, &data, &len);
    int64_t out_rc = 0;
    if (data && len > 0) {
        int64_t n = (int64_t)len;
        if (n > dst_cap) n = dst_cap;
        memcpy((void*)(uintptr_t)dst_ptr, data, (size_t)n);
        out_rc = n;
    }
    ichor_tls_sess_op_unlock(s);
    ichor_tls_sess_release_slot(sess_idx);
    return out_rc;
}

int64_t ichor_eco_tls_protocol_version(uint64_t sess_handle) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u) return -EINVAL;
    if (!ichor_tls_api.ssl_version) return 0;
    uint32_t sess_idx = 0;
    ichor_tls_session_t* s = NULL;
    if (!ichor_tls_sess_acquire(sess_handle, &sess_idx, &s)) return -EINVAL;
    ichor_tls_sess_op_lock(s);
    int64_t ver = (int64_t)ichor_tls_api.ssl_version(s->ssl);
    ichor_tls_sess_op_unlock(s);
    ichor_tls_sess_release_slot(sess_idx);
    return ver;
}

int64_t ichor_eco_tls_peer_sni(uint64_t sess_handle, uint64_t dst_ptr, int64_t dst_cap) {
    if (!ichor_tls_ensure_loaded() || sess_handle == 0u || dst_ptr == 0 || dst_cap <= 0) return -EINVAL;
    if (!ichor_tls_api.ssl_get_servername) return 0;
    uint32_t sess_idx = 0;
    ichor_tls_session_t* s = NULL;
    if (!ichor_tls_sess_acquire(sess_handle, &sess_idx, &s)) return -EINVAL;
    ichor_tls_sess_op_lock(s);
    const char* name = ichor_tls_api.ssl_get_servername(s->ssl, ICHOR_TLSEXT_NAMETYPE_HOST_NAME);
    int64_t out_rc = 0;
    if (name) {
        size_t slen = strlen(name);
        int64_t n = (int64_t)slen;
        if (n > dst_cap) n = dst_cap;
        if (n > 0) memcpy((void*)(uintptr_t)dst_ptr, name, (size_t)n);
        out_rc = n;
    }
    ichor_tls_sess_op_unlock(s);
    ichor_tls_sess_release_slot(sess_idx);
    return out_rc;
}

