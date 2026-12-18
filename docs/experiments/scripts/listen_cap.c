// Experiment 0029: listen(backlog) for each backlog given, never accept,
// and connect until one fails. Shows macOS caps the queue at somaxconn.
//   cc -O listen_cap.c -o listen_cap && ./listen_cap 128

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
#include <arpa/inet.h>
#include <sys/socket.h>
int main(int argc, char **argv) {
  int backlog = atoi(argv[1]);
  int l = socket(AF_INET, SOCK_STREAM, 0);
  struct sockaddr_in a = {0}; a.sin_family = AF_INET; a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  bind(l, (struct sockaddr*)&a, sizeof a); listen(l, backlog);
  socklen_t n = sizeof a; getsockname(l, (struct sockaddr*)&a, &n);
  int i;
  for (i = 0; i < 2000; i++) {
    int c = socket(AF_INET, SOCK_STREAM, 0);
    if (connect(c, (struct sockaddr*)&a, sizeof a) < 0) { printf("backlog %d: connected %d, next: %s\n", backlog, i, strerror(errno)); return 0; }
  }
  printf("backlog %d: all %d connected\n", backlog, i);
}
