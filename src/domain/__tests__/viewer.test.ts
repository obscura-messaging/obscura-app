import type { ConversationItem, PixItem } from '../chats';
import { UNVERIFIED_IDENTITY, type Friend } from '../friends';
import {
  DEFAULT_VIDEO_DURATION_MS,
  displayMs,
  initSlideMedia,
  initialViewerCursor,
  ownStoryLabel,
  pixToSlide,
  pixViewerGroups,
  playbackStatus,
  resolveViewerCursor,
  slideInitialDurationMs,
  stepViewer,
  storyGroups,
  storyToSlide,
  storyViewerGroups,
  transitionSlideMedia,
  type StoryItem,
  type ViewerGroup,
  type ViewerSlide,
} from '../viewer';

function makeSlide(id: string, overrides: Partial<ViewerSlide> = {}): ViewerSlide {
  return {
    id,
    sentAt: 100,
    text: '',
    captionMeta: null,
    mediaType: null,
    ...overrides,
  };
}

function makeGroup(userId: string, slideIds: readonly string[]): ViewerGroup<ViewerSlide> {
  return {
    userId,
    username: userId,
    stories: slideIds.map(id => makeSlide(id)),
  };
}

describe('displayMs', () => {
  it.each<[number | undefined, number]>([
    [undefined, 5_000],
    [0, 5_000],
    [-1, 5_000],
    [-2_147_483_648, 5_000],
    [Number.NaN, 5_000],
    [Number.POSITIVE_INFINITY, 5_000],
    [3, 3_000],
  ])('maps %p seconds to %d ms', (seconds, expectedMs) => {
    expect(displayMs(seconds)).toBe(expectedMs);
  });
});

describe('ID-keyed cursor & reconciliation', () => {
  it('builds the initial cursor from initialGroupIdx with fallback to group 0 or null when empty', () => {
    const groups = [makeGroup('uA', ['a1', 'a2']), makeGroup('uB', ['b1'])];
    expect(initialViewerCursor(groups, 1)).toEqual({ groupId: 'uB', slideId: 'b1' });
    expect(initialViewerCursor(groups, 99)).toEqual({ groupId: 'uA', slideId: 'a1' });
    expect(initialViewerCursor([], 0)).toBeNull();
    expect(initialViewerCursor([makeGroup('uEmpty', [])], 0)).toBeNull();
  });

  it('stays pinned to the same slide when live groups reorder or earlier groups/slides change', () => {
    const cursor = { groupId: 'uBob', slideId: 'b2' };
    // Earlier group removed and earlier slide in Bob's group expired; a new group also appeared after.
    const updatedGroups = [makeGroup('uBob', ['b2', 'b3']), makeGroup('uCarol', ['c1'])];
    const resolved = resolveViewerCursor(cursor, updatedGroups);
    expect(resolved).toEqual({
      cursor: { groupId: 'uBob', slideId: 'b2' },
      groupIdx: 0,
      storyIdx: 0,
      group: updatedGroups[0],
      slide: updatedGroups[0].stories[0],
    });

    // A new group prepended before Bob shifts groupIdx from 0 to 1 without shifting slides.
    const prependedGroups = [makeGroup('uAlice', ['a1']), ...updatedGroups];
    const shifted = resolveViewerCursor(cursor, prependedGroups);
    expect(shifted?.groupIdx).toBe(1);
    expect(shifted?.storyIdx).toBe(0);
    expect(shifted?.slide.id).toBe('b2');
  });

  it('falls back to the first remaining slide when the active slide disappears, and returns null when group is gone or empty', () => {
    const groups = [makeGroup('uBob', ['b2', 'b3'])];
    const resolved = resolveViewerCursor({ groupId: 'uBob', slideId: 'b1' }, groups);
    expect(resolved?.cursor).toEqual({ groupId: 'uBob', slideId: 'b2' });
    expect(resolved?.storyIdx).toBe(0);

    expect(resolveViewerCursor(null, groups)).toBeNull();
    expect(resolveViewerCursor({ groupId: 'uGone', slideId: 'x1' }, groups)).toBeNull();
    expect(
      resolveViewerCursor({ groupId: 'uBob', slideId: 'b1' }, [makeGroup('uBob', [])]),
    ).toBeNull();
  });
});

describe('stepViewer', () => {
  const standard = [makeGroup('uA', ['a1', 'a2']), makeGroup('uB', ['b1', 'b2'])];
  const emptyNext = [makeGroup('uA', ['a1']), makeGroup('uEmpty', [])];
  const emptyPrev = [makeGroup('uEmpty', []), makeGroup('uB', ['b1'])];
  const emptyMiddle = [makeGroup('uA', ['a1']), makeGroup('uEmpty', []), makeGroup('uC', ['c1'])];

  type StepCase = [
    description: string,
    groups: ViewerGroup<ViewerSlide>[],
    cursor: { groupId: string; slideId: string } | null,
    action: 'advance' | 'rewind',
    lockRewind: boolean | undefined,
    expectedStep: ReturnType<typeof stepViewer>,
  ];

  it.each<StepCase>([
    [
      'advances within a group',
      standard,
      { groupId: 'uA', slideId: 'a1' },
      'advance',
      undefined,
      { kind: 'step', cursor: { groupId: 'uA', slideId: 'a2' } },
    ],
    [
      'turns cube forward to the next non-empty group',
      standard,
      { groupId: 'uA', slideId: 'a2' },
      'advance',
      undefined,
      { kind: 'turnCube', cursor: { groupId: 'uB', slideId: 'b1' }, direction: 1 },
    ],
    [
      'closes at the end of the last group',
      standard,
      { groupId: 'uB', slideId: 'b2' },
      'advance',
      undefined,
      { kind: 'close' },
    ],
    [
      'closes when all remaining groups are empty',
      emptyNext,
      { groupId: 'uA', slideId: 'a1' },
      'advance',
      undefined,
      { kind: 'close' },
    ],
    [
      'skips empty groups when advancing',
      emptyMiddle,
      { groupId: 'uA', slideId: 'a1' },
      'advance',
      undefined,
      { kind: 'turnCube', cursor: { groupId: 'uC', slideId: 'c1' }, direction: 1 },
    ],
    [
      'rewinds within a group',
      standard,
      { groupId: 'uB', slideId: 'b2' },
      'rewind',
      undefined,
      { kind: 'step', cursor: { groupId: 'uB', slideId: 'b1' } },
    ],
    [
      'turns cube backward to the previous non-empty group',
      standard,
      { groupId: 'uB', slideId: 'b1' },
      'rewind',
      undefined,
      { kind: 'turnCube', cursor: { groupId: 'uA', slideId: 'a1' }, direction: -1 },
    ],
    [
      'stays at the very beginning',
      standard,
      { groupId: 'uA', slideId: 'a1' },
      'rewind',
      undefined,
      { kind: 'stay' },
    ],
    [
      'stays when all preceding groups are empty',
      emptyPrev,
      { groupId: 'uB', slideId: 'b1' },
      'rewind',
      undefined,
      { kind: 'stay' },
    ],
    [
      'skips empty groups when rewinding',
      emptyMiddle,
      { groupId: 'uC', slideId: 'c1' },
      'rewind',
      undefined,
      { kind: 'turnCube', cursor: { groupId: 'uA', slideId: 'a1' }, direction: -1 },
    ],
    [
      'forbids rewinding when lockRewind is true (view-once pix)',
      standard,
      { groupId: 'uA', slideId: 'a2' },
      'rewind',
      true,
      { kind: 'stay' },
    ],
    ['closes when cursor is null', [], null, 'advance', undefined, { kind: 'close' }],
    [
      'closes when groups are empty',
      [],
      { groupId: 'uA', slideId: 'a1' },
      'advance',
      undefined,
      { kind: 'close' },
    ],
    [
      'closes when active group has no slides',
      [makeGroup('uA', [])],
      { groupId: 'uA', slideId: 'a1' },
      'rewind',
      undefined,
      { kind: 'close' },
    ],
  ])('%s', (_desc, groups, cursor, action, lockRewind, expectedStep) => {
    expect(stepViewer(cursor, groups, action, lockRewind)).toEqual(expectedStep);
  });
});

describe('slide media & playback', () => {
  const textSlide = makeSlide('sText', { text: 'hello', displayDuration: 4 });
  const photoSlide = makeSlide('sPhoto', { mediaType: 'photo', displayDuration: 7 });
  const videoSlide = makeSlide('sVideo', { mediaType: 'video' });
  const photoUri = 'file:///photo.jpg';
  const videoUri = 'file:///clip.mp4';

  it('computes initial durations for photos and videos', () => {
    expect(slideInitialDurationMs(textSlide)).toBe(4_000);
    expect(slideInitialDurationMs(photoSlide)).toBe(7_000);
    expect(slideInitialDurationMs(videoSlide)).toBe(DEFAULT_VIDEO_DURATION_MS);
  });

  it('starts text and cached photos ready, and uncached media loading', () => {
    expect(initSlideMedia(textSlide, null)).toEqual({
      slideId: 'sText',
      mediaType: null,
      durationMs: 4_000,
      status: 'ready',
      mediaUri: null,
    });
    const loadingPhoto = {
      slideId: 'sPhoto',
      mediaType: 'photo',
      durationMs: 7_000,
      status: 'loading',
      mediaUri: null,
    };
    expect(initSlideMedia(photoSlide, null)).toEqual(loadingPhoto);
    expect(initSlideMedia(photoSlide, photoUri)).toEqual({
      ...loadingPhoto,
      status: 'ready',
      mediaUri: photoUri,
    });
  });

  it('readies a loading photo on mediaLoaded and ignores mediaLoaded when not loading', () => {
    const ready = transitionSlideMedia(initSlideMedia(photoSlide, null), {
      type: 'mediaLoaded',
      uri: photoUri,
    });
    expect(ready).toEqual(initSlideMedia(photoSlide, photoUri));
    expect(transitionSlideMedia(ready, { type: 'mediaLoaded', uri: 'file:///other.jpg' })).toBe(
      ready,
    );
  });

  it('fails and retries, whether or not the media had been ready', () => {
    const loading = initSlideMedia(videoSlide, null);
    expect(transitionSlideMedia(loading, { type: 'retry' })).toBe(loading);

    const failed = transitionSlideMedia(loading, { type: 'mediaFailed' });
    expect(failed).toEqual({ ...loading, status: 'failed' });
    expect(transitionSlideMedia(failed, { type: 'retry' })).toEqual(loading);

    const ready = initSlideMedia(photoSlide, photoUri);
    expect(transitionSlideMedia(ready, { type: 'mediaFailed' })).toMatchObject({
      status: 'failed',
      mediaUri: null,
    });
  });

  it('holds a video back until its player has loaded it, then plays for its real length', () => {
    const downloading = initSlideMedia(videoSlide, null);
    const loaded = { type: 'videoLoaded', durationSeconds: 6.25 } as const;
    expect(transitionSlideMedia(downloading, loaded)).toBe(downloading);

    const downloaded = transitionSlideMedia(downloading, { type: 'mediaLoaded', uri: videoUri });
    expect(downloaded).toMatchObject({ status: 'loading', mediaUri: videoUri });
    expect(initSlideMedia(videoSlide, videoUri)).toEqual(downloaded);

    const ready = transitionSlideMedia(downloaded, loaded);
    expect(ready).toMatchObject({ status: 'ready', mediaUri: videoUri, durationMs: 6_250 });
    expect(transitionSlideMedia(ready, loaded)).toBe(ready);
  });

  it.each([0, -2, Number.NaN, Number.POSITIVE_INFINITY])(
    'plays for the default length when a video reports a duration of %p',
    durationSeconds => {
      const loading = initSlideMedia(videoSlide, videoUri);
      expect(transitionSlideMedia(loading, { type: 'videoLoaded', durationSeconds })).toMatchObject(
        { status: 'ready', durationMs: DEFAULT_VIDEO_DURATION_MS },
      );
    },
  );

  it('plays only ready media that nothing pauses', () => {
    const loading = initSlideMedia(photoSlide, null);
    const failed = transitionSlideMedia(loading, { type: 'mediaFailed' });
    const ready = initSlideMedia(photoSlide, photoUri);
    for (const paused of [true, false]) {
      expect(playbackStatus(loading, paused)).toBe('loading');
      expect(playbackStatus(failed, paused)).toBe('failed');
    }
    expect(playbackStatus(ready, true)).toBe('paused');
    expect(playbackStatus(ready, false)).toBe('playing');
  });

  it('keeps a slide reset or loaded while the cube turns paused until the turn ends', () => {
    const cached = initSlideMedia(photoSlide, photoUri);
    const downloaded = transitionSlideMedia(initSlideMedia(photoSlide, null), {
      type: 'mediaLoaded',
      uri: photoUri,
    });
    for (const media of [initSlideMedia(textSlide, null), cached, downloaded]) {
      expect(playbackStatus(media, true)).toBe('paused');
      expect(playbackStatus(media, false)).toBe('playing');
    }
  });
});

describe('slide projections & viewer groups', () => {
  const BOB: Friend = {
    userId: 'uBob',
    username: 'bob',
    status: 'accepted',
    identity: UNVERIFIED_IDENTITY,
  };
  const CAROL: Friend = {
    userId: 'uCarol',
    username: 'carol',
    status: 'accepted',
    identity: UNVERIFIED_IDENTITY,
  };
  const identity = { myUserId: 'uMe', myUsername: 'me', friends: [BOB, CAROL] };

  it('maps stories and pix into ViewerSlide and builds storyViewerGroups and pixViewerGroups', () => {
    const storyOlder: StoryItem = {
      id: 's1',
      authorUserId: BOB.userId,
      sentAt: 100,
      content: 'hello story',
      mediaType: 'photo',
      captionMeta: { style: 'bar', y: 0.5 },
      delivery: null,
    };
    const storyNewer: StoryItem = {
      id: 's2',
      authorUserId: BOB.userId,
      sentAt: 200,
      content: 'second story',
      mediaType: null,
      captionMeta: null,
      delivery: null,
    };
    const carolStory: StoryItem = {
      id: 's3',
      authorUserId: CAROL.userId,
      sentAt: 300,
      content: 'carol story',
      mediaType: null,
      captionMeta: null,
      delivery: null,
    };

    const grouped = storyGroups([storyNewer, storyOlder, carolStory], identity);
    expect(grouped.others.map(g => g.userId)).toEqual([CAROL.userId, BOB.userId]);
    expect(grouped.others[1].stories.map(s => s.sentAt)).toEqual([100, 200]);

    const pix1: PixItem = {
      kind: 'pix',
      id: 'p1',
      peerUserId: BOB.userId,
      authorUserId: BOB.userId,
      sentAt: 100,
      viewedAt: null,
      delivery: null,
      mediaType: 'video',
      caption: 'watch this',
      captionMeta: null,
      displayDuration: 10,
    };
    const pix2: PixItem = {
      ...pix1,
      id: 'p2',
      sentAt: 300,
      caption: null,
    };
    const unwantedPix: PixItem = {
      ...pix1,
      id: 'p_unwanted',
      sentAt: 150,
    };
    const msgWithWantedId: ConversationItem = {
      kind: 'message',
      id: 'm1',
      peerUserId: BOB.userId,
      authorUserId: BOB.userId,
      sentAt: 50,
      viewedAt: null,
      delivery: null,
      content: 'not a pix',
    };

    expect(storyToSlide(storyOlder)).toEqual({
      id: 's1',
      sentAt: 100,
      text: 'hello story',
      captionMeta: { style: 'bar', y: 0.5 },
      mediaType: storyOlder.mediaType,
    });
    expect(pixToSlide(pix1)).toEqual({
      id: 'p1',
      sentAt: 100,
      text: 'watch this',
      captionMeta: null,
      mediaType: pix1.mediaType,
      displayDuration: 10,
    });

    const viewer = storyViewerGroups([storyNewer, storyOlder, carolStory], identity, BOB.userId);
    expect(viewer).toEqual({
      groups: [
        { userId: CAROL.userId, username: 'carol', stories: [storyToSlide(carolStory)] },
        {
          userId: BOB.userId,
          username: 'bob',
          stories: [storyToSlide(storyOlder), storyToSlide(storyNewer)],
        },
      ],
      initialGroupIdx: 1,
    });
    expect(storyViewerGroups([storyOlder, carolStory], identity, 'uUnknown').initialGroupIdx).toBe(
      0,
    );
    expect(storyGroups([{ ...storyOlder, authorUserId: 'uStranger' }], identity)).toEqual({
      mine: { userId: 'uMe', username: 'me', stories: [] },
      others: [],
    });

    const ownStory: StoryItem = { ...storyOlder, id: 's_own', authorUserId: 'uMe' };
    const labelFor = (...stories: StoryItem[]) =>
      ownStoryLabel(storyGroups(stories, identity).mine);
    expect(labelFor()).toBe('My story');
    expect(labelFor(ownStory)).toBe('My story');
    expect(labelFor(ownStory, { ...ownStory, id: 's_own2', delivery: 'sending' })).toBe('Sending…');
    expect(labelFor({ ...ownStory, delivery: 'failed' })).toBe('Not delivered');

    expect(
      pixViewerGroups(
        [pix2, msgWithWantedId, unwantedPix, pix1],
        BOB.userId,
        'fallback',
        ['p1', 'p2', 'm1'],
        [CAROL, BOB],
      ),
    ).toEqual({
      groups: [
        { userId: BOB.userId, username: 'bob', stories: [pixToSlide(pix1), pixToSlide(pix2)] },
      ],
      initialGroupIdx: 0,
    });
    expect(pixViewerGroups([pix1], 'uUnlisted', 'fallbackName', ['p1'], [BOB])).toEqual({
      groups: [{ userId: 'uUnlisted', username: 'fallbackName', stories: [pixToSlide(pix1)] }],
      initialGroupIdx: 0,
    });
    expect(pixViewerGroups([msgWithWantedId], BOB.userId, 'fallback', ['m1'], [BOB])).toEqual({
      groups: [],
      initialGroupIdx: 0,
    });
  });
});
