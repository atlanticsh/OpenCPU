// An interactive terminal program: reads a line in the terminal's normal
// (canonical) mode, then switches to raw mode and reports each key until
// `q`. Exercises blocking reads, echo, line editing, termios and the window
// size ioctl.
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <termios.h>
#include <unistd.h>

int main(void) {
    struct winsize ws;
    if (ioctl(1, TIOCGWINSZ, &ws) == 0)
        printf("terminal %dx%d\n", ws.ws_col, ws.ws_row);

    printf("name? ");
    fflush(stdout);
    char name[64];
    if (!fgets(name, sizeof name, stdin)) {
        printf("\nno input\n");
        return 1;
    }
    name[strcspn(name, "\n")] = 0;
    printf("hello, %s!\n", name);

    struct termios saved, raw;
    if (tcgetattr(0, &saved) != 0) {
        printf("not a terminal\n");
        return 2;
    }
    raw = saved;
    raw.c_lflag &= ~(ICANON | ECHO);
    raw.c_cc[VMIN] = 1;
    raw.c_cc[VTIME] = 0;
    tcsetattr(0, TCSANOW, &raw);

    printf("press keys, q to quit\n");
    for (;;) {
        unsigned char c;
        if (read(0, &c, 1) != 1)
            break;
        if (c == 'q')
            break;
        printf("key %d\n", c);
    }
    tcsetattr(0, TCSANOW, &saved);
    printf("bye\n");
    return 0;
}
