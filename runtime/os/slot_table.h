#ifndef CAIMAN_RUNTIME_OS_SLOT_TABLE_H
#define CAIMAN_RUNTIME_OS_SLOT_TABLE_H

/* OS-independent (gen << 32) | slot handle table, intrusive op queues, and deadline min-heap. */
#include <stdlib.h>
#include <string.h>

enum {
    RT_OS_HFLAG_ACTIVE      = 1u << 0,
    RT_OS_HFLAG_CLOSING     = 1u << 1,
    RT_OS_HFLAG_SHORT_READ  = 1u << 2,
    RT_OS_HFLAG_READ_ONLY   = 1u << 3,
    RT_OS_HFLAG_EOF_LATCHED = 1u << 4,
    RT_OS_HFLAG_POLL_ONLY   = 1u << 5,
    RT_OS_HFLAG_IS_PIPE     = 1u << 6,
    RT_OS_HFLAG_IS_FILE     = 1u << 7,
    RT_OS_HFLAG_IS_SOCKET   = 1u << 8,
    RT_OS_HFLAG_NONBLOCK    = 1u << 9,
    RT_OS_HFLAG_IS_STDIN    = 1u << 10,
    RT_OS_HFLAG_APPEND      = 1u << 11
};

typedef struct rt_os_slot {
    intptr_t  os_fd;
    uint32_t  gen;
    uint32_t  flags;
    uint8_t   r_ready_edge;
    uint8_t   w_ready_edge;
    uint16_t  inflight;
    int32_t   poll_idx;
    int32_t   next_free;
    rt_os_op* rq_head;
    rt_os_op* rq_tail;
    rt_os_op* wq_head;
    rt_os_op* wq_tail;
} rt_os_slot;

typedef struct rt_os_poll_scratch {
    rt_os_op* prev;
    rt_os_op* next;
    int32_t   heap_idx;
    uint8_t   in_completed_q;
    uint8_t   dir; /* 0=none, 1=read, 2=write, 3=timer */
    uint16_t  _pad;
    uint32_t  cancel_err;
} rt_os_poll_scratch;

_Static_assert(sizeof(rt_os_poll_scratch) <= 64, "rt_os_poll_scratch must fit in rt_os_op.backend_scratch");

static inline rt_os_poll_scratch* rt_os_op_scratch(rt_os_op* op) { return (rt_os_poll_scratch*)(void*)op->backend_scratch; }

typedef struct rt_os_slot_table {
    rt_os_slot* entries;
    uint32_t    cap;
    uint32_t    open_count;
    int32_t     free_head;
    uint32_t    used_high;
} rt_os_slot_table;

static rt_os_slot_table rt_os_slots = { NULL, 0, 0, -1, 0 };

static inline rt_os_err
rt_os_slot_table_init(rt_os_slot_table* tbl, uint32_t capacity_hint) {
    uint32_t cap = capacity_hint > 256u ? capacity_hint : 256u;
    if (tbl == NULL) return RT_OS_ERR_INVALID;
    if (tbl->entries != NULL) return RT_OS_OK;
    tbl->entries = (rt_os_slot*)calloc((size_t)cap, sizeof(rt_os_slot));
    if (tbl->entries == NULL) return RT_OS_ERR_NOMEM;
    tbl->cap = cap;
    tbl->open_count = 0;
    tbl->free_head = -1;
    tbl->used_high = 0;
    return RT_OS_OK;
}

static inline void
rt_os_slot_table_destroy(rt_os_slot_table* tbl) {
    if (tbl == NULL) return;
    free(tbl->entries);
    tbl->entries = NULL;
    tbl->cap = 0;
    tbl->open_count = 0;
    tbl->free_head = -1;
    tbl->used_high = 0;
}

static inline rt_os_slot*
rt_os_slot_lookup(rt_os_slot_table* tbl, rt_os_handle h) {
    uint32_t idx, gen;
    rt_os_slot* s;
    if (h < 0 || tbl == NULL || tbl->entries == NULL) return NULL;
    idx = rt_os_handle_slot(h);
    gen = rt_os_handle_gen(h);
    if (idx >= tbl->used_high || gen == 0u) return NULL;
    s = &tbl->entries[idx];
    if ((s->flags & RT_OS_HFLAG_ACTIVE) == 0u) return NULL;
    if ((s->flags & RT_OS_HFLAG_CLOSING) != 0u) return NULL;
    if (s->gen != gen) return NULL;
    return s;
}

static inline rt_os_err
rt_os_slot_alloc(rt_os_slot_table* tbl, intptr_t os_fd, uint32_t flags, rt_os_handle* out) {
    uint32_t idx;
    rt_os_slot* s;
    if (tbl == NULL || out == NULL) return RT_OS_ERR_INVALID;
    if (tbl->entries == NULL) {
        rt_os_err err = rt_os_slot_table_init(tbl, 256u);
        if (err != RT_OS_OK) return err;
    }
    if (tbl->free_head >= 0) {
        idx = (uint32_t)tbl->free_head;
        s = &tbl->entries[idx];
        tbl->free_head = s->next_free;
        if (s->gen == 0u || s->gen > 0x7fffffffu) s->gen = 1u;
    } else {
        if (tbl->used_high >= tbl->cap) {
            uint32_t new_cap = tbl->cap < 0x40000000u ? tbl->cap * 2u : 0x7fffffffu;
            rt_os_slot* grown;
            if (new_cap <= tbl->cap) return RT_OS_ERR_NOMEM;
            grown = (rt_os_slot*)realloc(tbl->entries, (size_t)new_cap * sizeof(rt_os_slot));
            if (grown == NULL) return RT_OS_ERR_NOMEM;
            memset(grown + tbl->cap, 0, (size_t)(new_cap - tbl->cap) * sizeof(rt_os_slot));
            tbl->entries = grown;
            tbl->cap = new_cap;
        }
        idx = tbl->used_high++;
        s = &tbl->entries[idx];
        s->gen = 1u;
    }
    s->os_fd = os_fd;
    s->flags = flags | RT_OS_HFLAG_ACTIVE;
    s->r_ready_edge = 1u;
    s->w_ready_edge = 1u;
    s->inflight = 0u;
    s->poll_idx = -1;
    s->next_free = -1;
    s->rq_head = NULL;
    s->rq_tail = NULL;
    s->wq_head = NULL;
    s->wq_tail = NULL;
    tbl->open_count++;
    *out = rt_os_handle_pack(s->gen, idx);
    return RT_OS_OK;
}

static inline void
rt_os_slot_free(rt_os_slot_table* tbl, uint32_t idx) {
    rt_os_slot* s;
    if (tbl == NULL || tbl->entries == NULL || idx >= tbl->used_high) return;
    s = &tbl->entries[idx];
    if ((s->flags & RT_OS_HFLAG_ACTIVE) == 0u) return;
    s->gen = (s->gen >= 0x7fffffffu) ? 1u : (s->gen + 1u);
    s->flags = 0u;
    s->os_fd = -1;
    s->r_ready_edge = 0u;
    s->w_ready_edge = 0u;
    s->inflight = 0u;
    s->poll_idx = -1;
    s->rq_head = NULL;
    s->rq_tail = NULL;
    s->wq_head = NULL;
    s->wq_tail = NULL;
    s->next_free = tbl->free_head;
    tbl->free_head = (int32_t)idx;
    if (tbl->open_count > 0u) tbl->open_count--;
}

static inline int
rt_os_handle_valid(rt_os_handle h) {
    return rt_os_slot_lookup(&rt_os_slots, h) != NULL ? 1 : 0;
}

static inline void
rt_os_slot_q_push(rt_os_op** head, rt_os_op** tail, rt_os_op* op, uint8_t dir) {
    rt_os_poll_scratch* sc = rt_os_op_scratch(op);
    sc->prev = *tail;
    sc->next = NULL;
    sc->dir = dir;
    if (*tail != NULL) rt_os_op_scratch(*tail)->next = op;
    else *head = op;
    *tail = op;
}

static inline void
rt_os_slot_q_unlink(rt_os_op** head, rt_os_op** tail, rt_os_op* op) {
    rt_os_poll_scratch* sc = rt_os_op_scratch(op);
    if (sc->prev != NULL) rt_os_op_scratch(sc->prev)->next = sc->next;
    else *head = sc->next;
    if (sc->next != NULL) rt_os_op_scratch(sc->next)->prev = sc->prev;
    else *tail = sc->prev;
    sc->prev = NULL;
    sc->next = NULL;
    sc->dir = 0u;
}

/* ---- Deadline / timer binary min-heap ---- */

typedef struct rt_os_timer_heap {
    rt_os_op** items;
    uint32_t   len;
    uint32_t   cap;
} rt_os_timer_heap;

static inline void
rt_os_timer_heap_sift_up(rt_os_timer_heap* h, uint32_t i) {
    while (i > 0u) {
        uint32_t p = (i - 1u) / 2u;
        rt_os_op* tmp;
        if (h->items[p]->deadline_ns <= h->items[i]->deadline_ns) break;
        tmp = h->items[p];
        h->items[p] = h->items[i];
        h->items[i] = tmp;
        rt_os_op_scratch(h->items[p])->heap_idx = (int32_t)p;
        rt_os_op_scratch(h->items[i])->heap_idx = (int32_t)i;
        i = p;
    }
}

static inline void
rt_os_timer_heap_sift_down(rt_os_timer_heap* h, uint32_t i) {
    for (;;) {
        uint32_t l = 2u * i + 1u;
        uint32_t r = l + 1u;
        uint32_t smallest = i;
        rt_os_op* tmp;
        if (l < h->len && h->items[l]->deadline_ns < h->items[smallest]->deadline_ns) smallest = l;
        if (r < h->len && h->items[r]->deadline_ns < h->items[smallest]->deadline_ns) smallest = r;
        if (smallest == i) break;
        tmp = h->items[i];
        h->items[i] = h->items[smallest];
        h->items[smallest] = tmp;
        rt_os_op_scratch(h->items[i])->heap_idx = (int32_t)i;
        rt_os_op_scratch(h->items[smallest])->heap_idx = (int32_t)smallest;
        i = smallest;
    }
}

static inline rt_os_err
rt_os_timer_heap_push(rt_os_timer_heap* h, rt_os_op* op) {
    uint32_t idx;
    rt_os_poll_scratch* sc = rt_os_op_scratch(op);
    if (h->len >= h->cap) {
        uint32_t nc = h->cap > 0u ? h->cap * 2u : 64u;
        rt_os_op** grown = (rt_os_op**)realloc(h->items, (size_t)nc * sizeof(rt_os_op*));
        if (grown == NULL) return RT_OS_ERR_NOMEM;
        h->items = grown;
        h->cap = nc;
    }
    idx = h->len++;
    h->items[idx] = op;
    sc->heap_idx = (int32_t)idx;
    rt_os_timer_heap_sift_up(h, idx);
    return RT_OS_OK;
}

static inline void
rt_os_timer_heap_remove(rt_os_timer_heap* h, rt_os_op* op) {
    rt_os_poll_scratch* sc = rt_os_op_scratch(op);
    int32_t idx = sc->heap_idx;
    uint32_t last;
    rt_os_op* moved;
    if (idx < 0 || (uint32_t)idx >= h->len) return;
    last = --h->len;
    sc->heap_idx = -1;
    if ((uint32_t)idx == last) return;
    moved = h->items[last];
    h->items[idx] = moved;
    rt_os_op_scratch(moved)->heap_idx = idx;
    if (idx > 0 && h->items[((uint32_t)idx - 1u) / 2u]->deadline_ns > h->items[idx]->deadline_ns) {
        rt_os_timer_heap_sift_up(h, (uint32_t)idx);
    } else {
        rt_os_timer_heap_sift_down(h, (uint32_t)idx);
    }
}

static inline rt_os_op*
rt_os_timer_heap_pop(rt_os_timer_heap* h) {
    rt_os_op* top;
    if (h->len == 0u) return NULL;
    top = h->items[0];
    rt_os_timer_heap_remove(h, top);
    return top;
}

#endif /* CAIMAN_RUNTIME_OS_SLOT_TABLE_H */
