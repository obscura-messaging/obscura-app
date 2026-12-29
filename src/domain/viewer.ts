/**
 * Stories grouping, media attachment projection, and cursor state machine for the story and
 * view-once pix viewer.
 */

import type { CaptionMeta } from './caption';
import type { ConversationItem, DeliveryStatus, PixItem } from './chats';
import { displayNameFor, type Friend, type Identity } from './friends';

export type MediaType = 'photo' | 'video';

/** The decryption keys stay in the native core; the app downloads an attachment by its entry id. */
export interface MediaAttachment {
  id: string;
  mediaType: MediaType;
}

export interface StoryItem {
  id: string;
  authorUserId: string;
  sentAt: number;
  content: string;
  attachment: MediaAttachment | null;
  captionMeta: CaptionMeta | null;
  delivery: DeliveryStatus | null;
}

export interface ViewerSlide {
  id: string;
  sentAt: number;
  text: string;
  captionMeta: CaptionMeta | null;
  attachment: MediaAttachment | null;
  displayDuration?: number;
}

/** Seconds a photo shows when the sender chose no limit (0) or nothing. */
export const DEFAULT_DISPLAY_SECONDS = 5;

/**
 * Display time in ms. A value that is not a positive finite number falls back
 * to the default, so a peer cannot make a pix skip itself (and count as seen)
 * with a zero, negative or nonsense duration.
 */
export function displayMs(displayDuration: number | undefined): number {
  const secs =
    displayDuration !== undefined && Number.isFinite(displayDuration) && displayDuration > 0
      ? displayDuration
      : DEFAULT_DISPLAY_SECONDS;
  return secs * 1000;
}

export function storyToSlide(story: StoryItem): ViewerSlide {
  return {
    id: story.id,
    sentAt: story.sentAt,
    text: story.content,
    captionMeta: story.captionMeta,
    attachment: story.attachment,
  };
}

export function pixToSlide(pix: PixItem): ViewerSlide {
  return {
    id: pix.id,
    sentAt: pix.sentAt,
    text: pix.caption ?? '',
    captionMeta: pix.captionMeta,
    attachment: pix.attachment,
    displayDuration: pix.displayDuration,
  };
}

export interface ViewerGroup<E = StoryItem> {
  userId: string;
  /** From the friend graph, never a payload. */
  username: string;
  /** Oldest first. */
  stories: E[];
}

/**
 * Live stories grouped by authenticated author: mine, and those of accepted friends with the most
 * recently posting first. Stories from anyone else are hidden.
 */
export function storyGroups<E extends StoryItem = StoryItem>(
  stories: readonly E[],
  identity: Identity,
): { mine: ViewerGroup<E>; others: ViewerGroup<E>[] } {
  const ordered = [...stories].sort((a, b) => a.sentAt - b.sentAt);
  const groupOf = (userId: string, username: string): ViewerGroup<E> => ({
    userId,
    username,
    stories: ordered.filter(s => s.authorUserId === userId),
  });

  const authors = [...new Set(ordered.map(s => s.authorUserId))].filter(
    id => id !== identity.myUserId,
  );
  const others = authors.flatMap(userId => {
    const username = displayNameFor(userId, identity);
    return username === null ? [] : [groupOf(userId, username)];
  });
  const newest = (g: ViewerGroup<E>) => g.stories[g.stories.length - 1].sentAt;
  return {
    mine: groupOf(identity.myUserId, identity.myUsername),
    others: others.sort((a, b) => newest(b) - newest(a)),
  };
}

export function ownStoryLabel(mine: ViewerGroup): string {
  if (mine.stories.some(s => s.delivery === 'sending')) return 'Sending…';
  return mine.stories.some(s => s.delivery === 'failed') ? 'Not delivered' : 'My story';
}

export function pixViewerGroups(
  allMessages: readonly ConversationItem[],
  userId: string,
  username: string,
  entryIds: readonly string[],
  friends: readonly Friend[],
): { groups: ViewerGroup<ViewerSlide>[]; initialGroupIdx: number } {
  const wanted = new Set(entryIds);
  const stories = allMessages
    .filter((p): p is PixItem => p.kind === 'pix' && wanted.has(p.id))
    .sort((a, b) => a.sentAt - b.sentAt)
    .map(pixToSlide);
  const resolvedUsername = friends.find(f => f.userId === userId)?.username ?? username;
  return {
    groups: stories.length > 0 ? [{ userId, username: resolvedUsername, stories }] : [],
    initialGroupIdx: 0,
  };
}

export function storyViewerGroups(
  allStories: readonly StoryItem[],
  identity: Identity,
  initialUserId: string,
): { groups: ViewerGroup<ViewerSlide>[]; initialGroupIdx: number } {
  const { mine, others } = storyGroups(allStories, identity);
  const populated = [mine, ...others]
    .filter(g => g.stories.length > 0)
    .map(g => ({ ...g, stories: g.stories.map(storyToSlide) }));
  const idx = populated.findIndex(g => g.userId === initialUserId);
  return { groups: populated, initialGroupIdx: Math.max(0, idx) };
}

/** Stable pointer into the viewer, keyed by group author and slide ID rather than array indices. */
export interface ViewerCursor {
  readonly groupId: string;
  readonly slideId: string;
}

/** A cursor resolved against the current live `groups` list. */
export interface ResolvedViewerCursor {
  readonly cursor: ViewerCursor;
  readonly groupIdx: number;
  readonly storyIdx: number;
  readonly group: ViewerGroup<ViewerSlide>;
  readonly slide: ViewerSlide;
}

export type ViewerStep =
  | { readonly kind: 'stay' }
  | { readonly kind: 'step'; readonly cursor: ViewerCursor }
  | { readonly kind: 'turnCube'; readonly cursor: ViewerCursor; readonly direction: 1 | -1 }
  | { readonly kind: 'close' };

/** Return the initial ID-keyed cursor for `groups` starting at `initialGroupIdx`, or `null` if empty. */
export function initialViewerCursor(
  groups: readonly ViewerGroup<ViewerSlide>[],
  initialGroupIdx: number,
): ViewerCursor | null {
  const group = groups[initialGroupIdx] ?? groups[0];
  const slide = group?.stories[0];
  if (!group || !slide) return null;
  return { groupId: group.userId, slideId: slide.id };
}

/**
 * Reconcile an ID-keyed cursor against live `groups` updates so background store refreshes keep
 * the viewer anchored on the same slide even if groups reorder or earlier groups/slides change.
 * Falls back to the first remaining slide in the same group if the active slide disappeared, or
 * `null` if the group is gone or empty.
 */
export function resolveViewerCursor(
  cursor: ViewerCursor | null,
  groups: readonly ViewerGroup<ViewerSlide>[],
): ResolvedViewerCursor | null {
  if (!cursor) return null;
  const groupIdx = groups.findIndex(g => g.userId === cursor.groupId);
  if (groupIdx === -1) return null;
  const group = groups[groupIdx];
  if (group.stories.length === 0) return null;
  const exactIdx = group.stories.findIndex(s => s.id === cursor.slideId);
  const storyIdx = exactIdx === -1 ? 0 : exactIdx;
  const slide = group.stories[storyIdx];
  return {
    cursor: { groupId: group.userId, slideId: slide.id },
    groupIdx,
    storyIdx,
    group,
    slide,
  };
}

/**
 * Compute the next transition for an `'advance'` or `'rewind'` action against live `groups`.
 * When `lockRewind` is true (view-once pix), backward navigation is a no-op.
 */
export function stepViewer(
  cursor: ViewerCursor | null,
  groups: readonly ViewerGroup<ViewerSlide>[],
  action: 'advance' | 'rewind',
  lockRewind = false,
): ViewerStep {
  const resolved = resolveViewerCursor(cursor, groups);
  if (!resolved) return { kind: 'close' };
  const { groupIdx, storyIdx, group } = resolved;

  if (action === 'advance') {
    if (storyIdx < group.stories.length - 1) {
      return {
        kind: 'step',
        cursor: { groupId: group.userId, slideId: group.stories[storyIdx + 1].id },
      };
    }
    const nextGroup = groups.slice(groupIdx + 1).find(g => g.stories.length > 0);
    if (nextGroup) {
      return {
        kind: 'turnCube',
        cursor: { groupId: nextGroup.userId, slideId: nextGroup.stories[0].id },
        direction: 1,
      };
    }
    return { kind: 'close' };
  }

  if (lockRewind) {
    return { kind: 'stay' };
  }
  if (storyIdx > 0) {
    return {
      kind: 'step',
      cursor: { groupId: group.userId, slideId: group.stories[storyIdx - 1].id },
    };
  }
  for (let i = groupIdx - 1; i >= 0; i--) {
    if (groups[i].stories.length > 0) {
      return {
        kind: 'turnCube',
        cursor: { groupId: groups[i].userId, slideId: groups[i].stories[0].id },
        direction: -1,
      };
    }
  }
  return { kind: 'stay' };
}

/** Fallback progress bar duration for a video until `onLoad` reports its actual duration. */
export const DEFAULT_VIDEO_DURATION_MS = 15_000;

export type PauseReason = 'background' | 'transition';

interface SlidePlaybackBase {
  readonly slideId: string;
  readonly durationMs: number;
}

/**
 * Discriminated union for a single slide's playback lifecycle.
 * `'playing'` requires an empty `pauseReasons` tuple so playing while backgrounded or mid-cube
 * transition is unrepresentable, and `'failed'`/`'loading'` cannot play or spend a view-once pix.
 */
export type SlidePlaybackState =
  | (SlidePlaybackBase & {
      readonly status: 'loading';
      readonly mediaUri: null;
      readonly pauseReasons: readonly PauseReason[];
    })
  | (SlidePlaybackBase & {
      readonly status: 'playing';
      readonly mediaUri: string | null;
      readonly pauseReasons: readonly [];
    })
  | (SlidePlaybackBase & {
      readonly status: 'paused';
      readonly mediaUri: string | null;
      readonly pauseReasons: readonly [PauseReason, ...PauseReason[]];
    })
  | (SlidePlaybackBase & {
      readonly status: 'failed';
      readonly mediaUri: null;
      readonly error: string;
      readonly pauseReasons: readonly PauseReason[];
    });

export type SlidePlaybackEvent =
  | { readonly type: 'mediaLoaded'; readonly uri: string }
  | { readonly type: 'mediaFailed'; readonly error: string }
  | { readonly type: 'retry' }
  | { readonly type: 'durationResolved'; readonly durationSeconds: number }
  | { readonly type: 'pause'; readonly reason: PauseReason }
  | { readonly type: 'resume'; readonly reason: PauseReason };

function addPauseReason(
  reasons: readonly PauseReason[],
  reason: PauseReason,
): readonly [PauseReason, ...PauseReason[]] {
  return (reasons.includes(reason) ? reasons : [...reasons, reason]) as readonly [
    PauseReason,
    ...PauseReason[],
  ];
}

function removePauseReason(
  reasons: readonly PauseReason[],
  reason: PauseReason,
): readonly PauseReason[] {
  return reasons.filter(r => r !== reason);
}

function toReadyState(
  slideId: string,
  durationMs: number,
  mediaUri: string | null,
  pauseReasons: readonly PauseReason[],
): SlidePlaybackState {
  if (pauseReasons.length > 0) {
    return {
      slideId,
      durationMs,
      status: 'paused',
      mediaUri,
      pauseReasons: pauseReasons as readonly [PauseReason, ...PauseReason[]],
    };
  }
  return {
    slideId,
    durationMs,
    status: 'playing',
    mediaUri,
    pauseReasons: [],
  };
}

export function slideInitialDurationMs(slide: ViewerSlide): number {
  return slide.attachment?.mediaType === 'video'
    ? DEFAULT_VIDEO_DURATION_MS
    : displayMs(slide.displayDuration);
}

export function initSlidePlayback(
  slide: ViewerSlide,
  cachedUri: string | null,
  pauseReasons: readonly PauseReason[] = [],
): SlidePlaybackState {
  const durationMs = slideInitialDurationMs(slide);
  if (slide.attachment !== null && cachedUri === null) {
    return {
      slideId: slide.id,
      durationMs,
      status: 'loading',
      mediaUri: null,
      pauseReasons,
    };
  }
  return toReadyState(
    slide.id,
    durationMs,
    slide.attachment !== null ? cachedUri : null,
    pauseReasons,
  );
}

export function transitionSlidePlayback(
  state: SlidePlaybackState,
  event: SlidePlaybackEvent,
): SlidePlaybackState {
  switch (event.type) {
    case 'mediaLoaded':
      if (state.status !== 'loading') return state;
      return toReadyState(state.slideId, state.durationMs, event.uri, state.pauseReasons);
    case 'mediaFailed':
      return {
        slideId: state.slideId,
        durationMs: state.durationMs,
        status: 'failed',
        mediaUri: null,
        error: event.error,
        pauseReasons: state.pauseReasons,
      };
    case 'retry':
      if (state.status !== 'failed') return state;
      return {
        slideId: state.slideId,
        durationMs: state.durationMs,
        status: 'loading',
        mediaUri: null,
        pauseReasons: state.pauseReasons,
      };
    case 'durationResolved':
      if (!Number.isFinite(event.durationSeconds) || event.durationSeconds <= 0) {
        return state;
      }
      return { ...state, durationMs: Math.round(event.durationSeconds * 1000) };
    case 'pause': {
      const pauseReasons = addPauseReason(state.pauseReasons, event.reason);
      if (state.status === 'playing' || state.status === 'paused') {
        return {
          slideId: state.slideId,
          durationMs: state.durationMs,
          status: 'paused',
          mediaUri: state.mediaUri,
          pauseReasons,
        };
      }
      return { ...state, pauseReasons };
    }
    case 'resume': {
      const pauseReasons = removePauseReason(state.pauseReasons, event.reason);
      if (state.status === 'paused') {
        return toReadyState(state.slideId, state.durationMs, state.mediaUri, pauseReasons);
      }
      if (state.status === 'playing') {
        return state;
      }
      return { ...state, pauseReasons };
    }
  }
}

/**
 * Whether the slide is actively displayed on screen and eligible to be marked seen.
 * Loading, failed, and paused slides never spend a view-once pix.
 */
export function isSlideDisplayed(state: SlidePlaybackState): boolean {
  return state.status === 'playing';
}
