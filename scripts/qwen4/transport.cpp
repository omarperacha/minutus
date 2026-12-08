#include "transport.h"

#include <cerrno>
#include <cstring>
#include <cstdlib>
#include <fcntl.h>
#include <stdexcept>
#include <sys/event.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

namespace qw4 {
namespace {

constexpr std::array<uint8_t, 4> handshake{'Q', 'W', '4', protocol_version};
constexpr size_t file_count = 4;

void write_exact(const uint8_t * cursor, size_t length) {
    while (length != 0) {
        const auto count = write(STDOUT_FILENO, cursor, length);
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count <= 0) {
            throw std::runtime_error("closed response channel");
        }
        cursor += count;
        length -= static_cast<size_t>(count);
    }
}

} // namespace

bool read_exact(void * target, size_t length, bool allow_eof) {
    auto * cursor = static_cast<uint8_t *>(target);
    const auto * start = cursor;
    while (length != 0) {
        const auto count = read(STDIN_FILENO, cursor, length);
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count == 0 && allow_eof && cursor == start) {
            return false;
        }
        if (count <= 0) {
            throw std::runtime_error("incomplete request");
        }
        cursor += count;
        length -= static_cast<size_t>(count);
    }
    return true;
}

uint32_t read_u32(const uint8_t * bytes) {
    return uint32_t(bytes[0]) | (uint32_t(bytes[1]) << 8)
           | (uint32_t(bytes[2]) << 16) | (uint32_t(bytes[3]) << 24);
}

void put_u32(uint8_t * bytes, uint32_t value) {
    for (size_t index = 0; index < 4; ++index) {
        bytes[index] = static_cast<uint8_t>(value >> (index * 8));
    }
}

void emit(Event event, uint32_t id, const uint8_t * payload, uint32_t length) {
    std::array<uint8_t, 9> header{static_cast<uint8_t>(event)};
    put_u32(header.data() + 1, id);
    put_u32(header.data() + 5, length);
    write_exact(header.data(), header.size());
    write_exact(payload, length);
}

void watch_host() {
    // Darwin's read filter reports peer EOF even during a long native call.
    // The watcher leaves request bytes for the main worker to consume.
    const auto notifications = kqueue();
    if (notifications < 0) {
        std::_Exit(1);
    }
    struct kevent event{};
    EV_SET(&event, STDIN_FILENO, EVFILT_READ, EV_ADD | EV_CLEAR, 0, 0, nullptr);
    if (kevent(notifications, &event, 1, nullptr, 0, nullptr) != 0) {
        std::_Exit(1);
    }
    for (;;) {
        const auto result = kevent(notifications, nullptr, 0, &event, 1, nullptr);
        if (result == -1 && errno == EINTR) {
            continue;
        }
        if (result != 1 || (event.flags & EV_ERROR) != 0) {
            std::_Exit(1);
        }
        if ((event.flags & EV_EOF) != 0) {
            std::_Exit(0);
        }
    }
}

ModelFiles::~ModelFiles() {
    for (auto fd : descriptors_) {
        if (fd >= 0) {
            close(fd);
        }
    }
}

void ModelFiles::receive() {
    std::array<uint8_t, handshake.size()> marker{};
    iovec bytes{marker.data(), marker.size()};
    alignas(cmsghdr) char control[CMSG_SPACE(sizeof(int) * file_count)]{};
    msghdr message{};
    message.msg_iov = &bytes;
    message.msg_iovlen = 1;
    message.msg_control = control;
    message.msg_controllen = sizeof(control);
    ssize_t count;
    do {
        count = recvmsg(STDIN_FILENO, &message, MSG_WAITALL);
    } while (count < 0 && errno == EINTR);
    auto * rights = CMSG_FIRSTHDR(&message);
    if (count != static_cast<ssize_t>(marker.size()) || marker != handshake
        || (message.msg_flags & (MSG_CTRUNC | MSG_TRUNC)) != 0 || !rights
        || rights->cmsg_level != SOL_SOCKET || rights->cmsg_type != SCM_RIGHTS
        || rights->cmsg_len != CMSG_LEN(sizeof(int) * file_count)
        || CMSG_NXTHDR(&message, rights) != nullptr) {
        throw std::runtime_error("invalid model descriptor handshake");
    }
    std::memcpy(descriptors_.data(), CMSG_DATA(rights), sizeof(int) * file_count);
    for (const auto fd : descriptors_) {
        struct stat metadata{};
        const auto flags = fcntl(fd, F_GETFL);
        if (fd <= STDERR_FILENO || flags == -1 || (flags & O_ACCMODE) != O_RDONLY
            || fstat(fd, &metadata) != 0 || !S_ISREG(metadata.st_mode)
            || fcntl(fd, F_SETFD, FD_CLOEXEC) == -1
            || lseek(fd, 0, SEEK_SET) != 0) {
            throw std::runtime_error("invalid read-only model descriptor");
        }
    }
}

std::string ModelFiles::path(size_t position) const {
    return "/dev/fd/" + std::to_string(descriptors_.at(position));
}

} // namespace qw4
