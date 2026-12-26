#include <cstdint>
#include <cstdio>
#include <cstring>

constexpr int PAGE_SIZE = 256;
uint8_t page[PAGE_SIZE];

void put(int at, uint16_t v) {
    memcpy(page + at, &v, 2);
}

uint16_t get(int at) {
    uint16_t v;
    memcpy(&v, page + at, 2);
    return v;
}

void init() {
    memset(page, 0, PAGE_SIZE);
    put(2, PAGE_SIZE);
}

void insert(uint16_t key, const char *value) {
    // 실제 값 (=셀) 넣기
    uint16_t n = strlen(value);
    uint16_t len = strlen(value) + 2;
    uint16_t at = get(2) - len;
    put(at, key);
    memcpy(page + at + 2, value, n);

    // 값에 매칭되는 번호표 (슬롯) 넣기
    uint16_t count = get(0);
    int pos = 0;
    while (pos < count) {
        int other_adr = get(6 + pos * 4);   // pos번 번호표가 가리키는 셀
        int other_key = get(other_adr);     // 그 셀의 키
        if (other_key > key) break;         // 나보다 크면 여기가 내 자리
        pos++;
    }
    printf("key %d -> pos %d\n", key, pos);  // 확인용

    int slot = 6 + pos * 4;
    memmove(page + slot + 4, page + slot, (count - pos) * 4); // 밀어내기
    put(slot, at);
    put(slot + 2, len);
    put(0, count + 1);
    put(2, at);
}

void dump() {
    printf("count=%d free_end=%d frag=%d\n", get(0), get(2), get(4));
    for (int i = 0; i < get(0); i++) {
        int slot = 6 + i * 4;
        uint16_t cell_adr = get(slot);
        uint16_t cell_len = get(slot + 2);

        int key = get(cell_adr);                 // 키
        int value_start = cell_adr + 2;          // 값이 시작하는 칸
        int value_len = cell_len - 2;            // 값의 글자 수

        printf("  [%d] %d=", i, key);            // ① 번호와 키
        for (int j = 0; j < value_len; j++)      // ② 값을 한 글자씩
            printf("%c", page[value_start + j]);
        printf("\n");                            // ③ 줄바꿈

    }
}

bool remove_key(uint16_t key) {
    uint16_t count = get(0);
    for (int pos = 0; pos < count; pos++) {
        int slot = 6 + pos * 4;
        int cell_adr = get(slot);
        int cell_len = get(slot + 2);
        if (get(cell_adr) != key)               // 내가 찾는 줄이 아니면 다음
            continue;

        put(4, get(4) + cell_len);              // ① 구멍 크기에 더하기
        memmove(page + slot, page + slot + 4,   // ② 뒤의 번호표를 앞으로 (도착, 출발)
                (count - pos - 1) * 4);
        put(0, count - 1);                      // ③ 줄 개수
        return true;
    }
    return false;                               // 그런 키가 없음
}

void compact() {
    uint8_t old[PAGE_SIZE];
    memcpy(old, page, PAGE_SIZE);              // ① 복사본

    int end = PAGE_SIZE;                       // ②
    for (int i = 0; i < get(0); i++) {
        int slot = 6 + i * 4;
        int cell_adr = get(slot);
        int cell_len = get(slot + 2);

        end -= cell_len;                                // 셀 크기만큼 앞으로
        memcpy(page + end, old + cell_adr, cell_len);   // (도착, 옛 자리)
        put(slot, end);                                 // ③ 번호표의 위치 고치기
    }
    put(2, end);                                        // ④ free_end
    put(4, 0);                                          // frag
}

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