/* A hidden Wayland display for tests: one window, never on a real screen. Commands come on stdin, one a line:
 *   move X Y | press | release | key CODE down|up | frames | hide | show | away | back
 * Usage: display WIDTH HEIGHT COMMAND [ARGUMENTS]. It ends with the command. Built and used by scripts/shots.sh. */
#define _POSIX_C_SOURCE 200809L
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <wayland-server-core.h>
#include <wlr/backend/headless.h>
#include <wlr/interfaces/wlr_keyboard.h>
#include <wlr/render/allocator.h>
#include <wlr/render/wlr_renderer.h>
#include <wlr/types/wlr_compositor.h>
#include <wlr/types/wlr_data_device.h>
#include <wlr/types/wlr_output.h>
#include <wlr/types/wlr_output_layout.h>
#include <wlr/types/wlr_scene.h>
#include <wlr/types/wlr_screencopy_v1.h>
#include <wlr/types/wlr_seat.h>
#include <wlr/types/wlr_subcompositor.h>
#include <wlr/types/wlr_viewporter.h>
#include <wlr/types/wlr_xdg_output_v1.h>
#include <wlr/types/wlr_xdg_shell.h>
#include <xkbcommon/xkbcommon.h>

static struct wl_display *display;
static struct wlr_scene *scene;
static struct wlr_scene_output *view;
static struct wlr_seat *seat;
static struct wlr_keyboard keyboard;
static struct wlr_xdg_toplevel *top;
static int width, height, frames;
static bool hidden, away;
static double at_x, at_y;

static uint32_t ms(void) {
	struct timespec t;
	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1000 + t.tv_nsec / 1000000;
}

static void on_frame(struct wl_listener *l, void *data) {
	struct timespec now;
	wlr_scene_output_commit(view, NULL);
	clock_gettime(CLOCK_MONOTONIC, &now);
	if (!hidden) wlr_scene_output_send_frame_done(view, &now);
}

static void on_commit(struct wl_listener *l, void *data) {
	struct wlr_xdg_surface *s = top ? top->base : NULL;
	if (!s) return;
	if (s->initial_commit) {
		wlr_xdg_toplevel_set_size(top, width, height);
		wlr_xdg_toplevel_set_activated(top, true);
	}
	if (s->surface->current.committed & WLR_SURFACE_STATE_BUFFER) frames++;
	if (s->surface->mapped && !away && seat->keyboard_state.focused_surface != s->surface)
		wlr_seat_keyboard_notify_enter(seat, s->surface, keyboard.keycodes, keyboard.num_keycodes, &keyboard.modifiers);
}

static void on_gone(struct wl_listener *l, void *data) {
	wl_list_remove(&l->link);
	free(l);
	top = NULL;
}

static void on_commit_gone(struct wl_listener *l, void *data);
struct watch { struct wl_listener commit, gone; };
static void on_commit_gone(struct wl_listener *l, void *data) {
	struct watch *w = wl_container_of(l, w, gone);
	wl_list_remove(&w->commit.link);
	wl_list_remove(&w->gone.link);
	free(w);
}

static void on_toplevel(struct wl_listener *l, void *data) {
	top = data;
	struct wlr_scene_tree *tree = wlr_scene_xdg_surface_create(&scene->tree, top->base);
	top->base->data = tree;
	struct watch *w = calloc(1, sizeof *w);
	w->commit.notify = on_commit;
	wl_signal_add(&top->base->surface->events.commit, &w->commit);
	w->gone.notify = on_commit_gone;
	wl_signal_add(&top->base->surface->events.destroy, &w->gone);
	struct wl_listener *gone = calloc(1, sizeof *gone);
	gone->notify = on_gone;
	wl_signal_add(&top->events.destroy, gone);
}

static void on_popup_commit(struct wl_listener *l, void *data) {
	struct wlr_surface *s = data;
	struct wlr_xdg_popup *popup = wlr_xdg_popup_try_from_wlr_surface(s);
	if (!popup || !popup->base->initial_commit) return;
	/* Like a real screen: what opens stays inside it. */
	struct wlr_box all = { 0, 0, width, height };
	wlr_xdg_popup_unconstrain_from_box(popup, &all);
}

static void on_popup(struct wl_listener *l, void *data) {
	struct wlr_xdg_popup *popup = data;
	struct wlr_xdg_surface *parent = wlr_xdg_surface_try_from_wlr_surface(popup->parent);
	popup->base->data = wlr_scene_xdg_surface_create(parent->data, popup->base);
	struct watch *w = calloc(1, sizeof *w);
	w->commit.notify = on_popup_commit;
	wl_signal_add(&popup->base->surface->events.commit, &w->commit);
	w->gone.notify = on_commit_gone;
	wl_signal_add(&popup->base->surface->events.destroy, &w->gone);
}

static void on_cursor(struct wl_listener *l, void *data) {}

static void point(void) {
	double x, y;
	struct wlr_scene_node *node = wlr_scene_node_at(&scene->tree.node, at_x, at_y, &x, &y);
	struct wlr_scene_surface *s = node && node->type == WLR_SCENE_NODE_BUFFER ? wlr_scene_surface_try_from_buffer(wlr_scene_buffer_from_node(node)) : NULL;
	if (!s) return wlr_seat_pointer_clear_focus(seat);
	wlr_seat_pointer_notify_enter(seat, s->surface, x, y);
	wlr_seat_pointer_notify_motion(seat, ms(), x, y);
}

static void run(const char *line) {
	int code;
	char how[8];
	if (sscanf(line, "move %lf %lf", &at_x, &at_y) == 2) point();
	else if (!strncmp(line, "press", 5) || !strncmp(line, "release", 7)) {
		point();
		wlr_seat_pointer_notify_button(seat, ms(), 0x110, line[0] == 'p' ? WL_POINTER_BUTTON_STATE_PRESSED : WL_POINTER_BUTTON_STATE_RELEASED);
	} else if (sscanf(line, "key %d %7s", &code, how) == 2) {
		struct wlr_keyboard_key_event e = {.time_msec = ms(), .keycode = code, .update_state = true, .state = !strcmp(how, "down") ? WL_KEYBOARD_KEY_STATE_PRESSED : WL_KEYBOARD_KEY_STATE_RELEASED};
		wlr_keyboard_notify_key(&keyboard, &e);
		wlr_seat_keyboard_notify_key(seat, e.time_msec, code, e.state);
		wlr_seat_keyboard_notify_modifiers(seat, &keyboard.modifiers);
	} else if (!strncmp(line, "away", 4) || !strncmp(line, "back", 4)) {
		away = line[0] == 'a';
		if (top) wlr_xdg_toplevel_set_activated(top, !away);
		if (away) wlr_seat_keyboard_notify_clear_focus(seat);
	} else if (!strncmp(line, "frames", 6)) {
		printf("frames %d at %u\n", frames, ms());
		fflush(stdout);
	} else if (!strncmp(line, "hide", 4) || !strncmp(line, "show", 4)) {
		hidden = line[0] == 'h';
		if (top) wlr_xdg_toplevel_set_suspended(top, hidden);
		if (!hidden) wlr_output_schedule_frame(view->output);
	}
	wlr_seat_pointer_notify_frame(seat);
}

static int on_input(int fd, uint32_t mask, void *data) {
	static char text[4096];
	static size_t used;
	ssize_t n = read(fd, text + used, sizeof text - 1 - used);
	if (n <= 0) return wl_event_source_remove(*(struct wl_event_source **)data), 0;
	text[used += n] = 0;
	char *line = text, *end;
	for (; (end = strchr(line, '\n')); line = end + 1) {
		*end = 0;
		run(line);
	}
	memmove(text, line, strlen(line) + 1);
	used = strlen(text);
	return 0;
}

static int status;
static int on_child(int signal, void *data) {
	if (waitpid(*(pid_t *)data, &status, WNOHANG) > 0) wl_display_terminate(display);
	return 0;
}

static const struct wlr_keyboard_impl keys = {.name = "test"};
#define LISTEN(signal, function) static struct wl_listener function##_l = {.notify = function}; wl_signal_add(signal, &function##_l)

int main(int argc, char **argv) {
	if (argc < 4) return 2;
	width = atoi(argv[1]);
	height = atoi(argv[2]);
	display = wl_display_create();
	struct wl_event_loop *loop = wl_display_get_event_loop(display);
	/* Headless and nothing else: this must never find the real screen. */
	struct wlr_backend *backend = wlr_headless_backend_create(loop);
	struct wlr_renderer *renderer = wlr_renderer_autocreate(backend);
	if (!renderer) return 3;
	wlr_renderer_init_wl_display(renderer, display);
	struct wlr_allocator *allocator = wlr_allocator_autocreate(backend, renderer);
	wlr_compositor_create(display, 6, renderer);
	wlr_subcompositor_create(display);
	wlr_data_device_manager_create(display);
	wlr_viewporter_create(display);
	wlr_screencopy_manager_v1_create(display);
	struct wlr_output_layout *layout = wlr_output_layout_create(display);
	wlr_xdg_output_manager_v1_create(display, layout);
	scene = wlr_scene_create();
	/* Something behind the window, so see-through parts can be judged. */
	wlr_scene_rect_create(&scene->tree, width, height, (float[]){.16, .13, .20, 1});
	struct wlr_xdg_shell *shell = wlr_xdg_shell_create(display, 6);
	LISTEN(&shell->events.new_toplevel, on_toplevel);
	LISTEN(&shell->events.new_popup, on_popup);
	seat = wlr_seat_create(display, "seat0");
	wlr_seat_set_capabilities(seat, WL_SEAT_CAPABILITY_POINTER | WL_SEAT_CAPABILITY_KEYBOARD);
	LISTEN(&seat->events.request_set_cursor, on_cursor);
	wlr_keyboard_init(&keyboard, &keys, "test");
	struct xkb_context *xkb = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
	wlr_keyboard_set_keymap(&keyboard, xkb_keymap_new_from_names(xkb, &(struct xkb_rule_names){.layout = "us"}, XKB_KEYMAP_COMPILE_NO_FLAGS));
	wlr_seat_set_keyboard(seat, &keyboard);

	const char *socket = wl_display_add_socket_auto(display);
	if (!socket || !wlr_backend_start(backend)) return 3;
	struct wlr_output *output = wlr_headless_add_output(backend, width, height);
	wlr_output_init_render(output, allocator, renderer);
	struct wlr_output_state state;
	wlr_output_state_init(&state);
	wlr_output_state_set_enabled(&state, true);
	wlr_output_state_set_custom_mode(&state, width, height, 60000);
	wlr_output_commit_state(output, &state);
	wlr_output_state_finish(&state);
	view = wlr_scene_output_create(scene, output);
	wlr_output_layout_add_auto(layout, output);
	LISTEN(&output->events.frame, on_frame);

	pid_t child = 0;
	wl_event_loop_add_signal(loop, SIGCHLD, on_child, &child);
	child = fork();
	if (child == 0) {
		sigset_t none;
		sigemptyset(&none);
		sigprocmask(SIG_SETMASK, &none, NULL);
		setenv("WAYLAND_DISPLAY", socket, 1);
		execvp(argv[3], argv + 3);
		_exit(127);
	}
	static struct wl_event_source *input;
	input = wl_event_loop_add_fd(loop, 0, WL_EVENT_READABLE, on_input, &input);
	wlr_output_schedule_frame(output);
	wl_display_run(display);
	wl_display_destroy_clients(display);
	return WIFEXITED(status) ? WEXITSTATUS(status) : 1;
}
