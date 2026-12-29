#include <fcntl.h>     // open
#include <unistd.h>    // write, read, fsync, close
#include <cstdio>
#include <cstdlib>   // getenv
#include <cstring>
#include "../d2/page.hpp"

bool commit() {
    int fd = open("wal.log", O_WRONLY | O_CREAT | O_APPEND, 0600);
    if (fd < 0) { perror("open"); return false; }

    bool ok = write(fd, "P", 1) == 1
           && write(fd, page, PAGE_SIZE) == PAGE_SIZE
           && (getenv("SLOW") ? sleep(1), true : true)      // 실험용: 도장 찍기 전에 1초 쉬기
           && write(fd, "C", 1) == 1
           && fsync(fd) == 0;
    if (!ok) perror("commit");
    close(fd);
    return ok;
}

void recover() {
    int fd = open("wal.log", O_RDWR, 0600);
    if (fd < 0) { 
        perror("open");
        return; 
    }

    off_t good_end = 0;
    uint8_t tmp[PAGE_SIZE];
    char type, mark;
    while (read(fd, &type, 1) == 1 && type == 'P') {
        if (read(fd, tmp, PAGE_SIZE) != PAGE_SIZE) {
            perror("read");
            break;
        }
        if (read(fd, &mark, 1) != 1 || mark != 'C') {
            fprintf(stderr, "incomplete transaction\n");
            break;
        }
        memcpy(page, tmp, PAGE_SIZE);
        good_end += PAGE_SIZE + 2;  // +2 for 'P' and 'C'
    }
    if (ftruncate(fd, good_end) < 0) {
        perror("ftruncate");
    }
    close(fd);
}


int main(int argc, char **argv) {
    init();
    if (argc > 1 && strcmp(argv[1], "write") == 0) {
        insert(30, "banana");
        commit();                 // 첫 번째
        insert(10, "apple");
        commit();                 // 두 번째
    } else {
        recover();
    }
    dump();
    return 0;
}