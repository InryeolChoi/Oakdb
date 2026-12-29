#include "page.hpp"

int main() {
    init();
    insert(30, "banana");
    insert(10, "apple");
    insert(20, "cherry");
    dump();
    remove_key(20);
    compact();
    dump();
    return 0;
}
