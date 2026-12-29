// D2에서 직접 만든 256바이트 slotted page: 선언
#pragma once
#include <cstdint>

constexpr int PAGE_SIZE = 256;
extern uint8_t page[PAGE_SIZE];

void put(int at, uint16_t v);
uint16_t get(int at);
void init();
void insert(uint16_t key, const char *value);
void dump();
bool remove_key(uint16_t key);
void compact();
