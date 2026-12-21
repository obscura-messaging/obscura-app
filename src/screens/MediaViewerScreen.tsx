import React, { useState, useEffect, useCallback, useRef, useMemo, useReducer } from 'react';
import {
  View,
  Text,
  TouchableOpacity,
  StyleSheet,
  Animated,
  AppState,
  Easing,
  Image,
  ActivityIndicator,
  useWindowDimensions,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import Video, { type OnLoadData } from 'react-native-video';
import { CaptionView } from '../components/Caption';
import { CloseIcon } from '../components/icons';
import { Avatar } from '../components/Avatar';
import { errorMessage } from '../domain/errors';
import {
  initSlidePlayback,
  initialViewerCursor,
  isSlideDisplayed,
  pixViewerGroups,
  resolveViewerCursor,
  stepViewer,
  storyViewerGroups,
  transitionSlidePlayback,
  type PauseReason,
  type SlidePlaybackEvent,
  type SlidePlaybackState,
  type ViewerCursor,
  type ViewerGroup,
  type ViewerSlide,
} from '../domain/viewer';
import { loadAttachmentUri } from '../state/media';
import { useIdentity, useMessages, useStories, markSeen } from '../state/store';
import { timeAgo } from '../utils/format';
import { logError } from '../utils/log';
import type { RootStackScreenProps } from '../navigation/types';
import { colors } from '../styles';

/** How long one turn of the 3D cube transition takes. */
const CUBE_MS = 300;
/** Perspective distance as a multiple of the screen width. Larger is flatter. */
const CUBE_PERSPECTIVE = 2;

/**
 * Turn a full-screen face by `angle` about a vertical axis half a screen behind the screen centre:
 * one face of a cube as wide as the screen. At 0deg the face is flat; at -90deg it is edge-on at
 * the left; at 90deg edge-on at the right. React Native has no translateZ, so the depth offset is a
 * translateX wrapped in quarter turns: Tz(d) = Ry(90) Tx(-d) Ry(-90).
 */
function cubeFace(width: number, angle: Animated.AnimatedInterpolation<string>) {
  return [
    { perspective: width * CUBE_PERSPECTIVE },
    { rotateY: '90deg' },
    { translateX: width / 2 },
    { rotateY: angle },
    { translateX: -width / 2 },
    { rotateY: '-90deg' },
  ];
}

/** A group's slide as it was when the cube started turning. */
interface Face {
  group: ViewerGroup<ViewerSlide>;
  storyIdx: number;
  mediaUri: string | null;
}
interface Transition {
  outgoing: Face;
  direction: 1 | -1;
}

type PlaybackAction =
  | { readonly type: 'event'; readonly event: SlidePlaybackEvent; readonly slideId?: string }
  | {
      readonly type: 'reset';
      readonly slide: ViewerSlide;
      readonly cachedUri: string | null;
      readonly pauseReasons: readonly PauseReason[];
    };

function playbackReducer(
  state: SlidePlaybackState | null,
  action: PlaybackAction,
): SlidePlaybackState | null {
  if (action.type === 'reset') {
    return initSlidePlayback(action.slide, action.cachedUri, action.pauseReasons);
  }
  if (!state) return null;
  if (action.slideId !== undefined && state.slideId !== action.slideId) return state;
  return transitionSlidePlayback(state, action.event);
}

interface ViewerFaceProps {
  group: ViewerGroup<ViewerSlide>;
  storyIdx: number;
  mediaUri: string | null;
  mediaLoading: boolean;
  mediaFailed: boolean;
  /** The playing segment's progress, or null to draw it finished (a face that is turning away). */
  progress: Animated.Value | null;
  paused: boolean;
  onVideoLoad?: (data: OnLoadData) => void;
  onVideoEnd?: () => void;
  onVideoError?: (e: unknown) => void;
  onClose?: () => void;
  style?: React.ComponentProps<typeof Animated.View>['style'];
}

function ViewerFace({
  group,
  storyIdx,
  mediaUri,
  mediaLoading,
  mediaFailed,
  progress,
  paused,
  onVideoLoad,
  onVideoEnd,
  onVideoError,
  onClose,
  style,
}: ViewerFaceProps) {
  const { width: W, height: H } = useWindowDimensions();
  const insets = useSafeAreaInsets();
  const slide = group.stories[storyIdx];
  const isVideo = slide.attachment?.mediaType === 'video';
  const { text, captionMeta } = slide;

  return (
    <Animated.View style={[styles.face, style]}>
      {mediaUri &&
        (isVideo ? (
          <Video
            source={{ uri: mediaUri, type: 'mp4' }}
            style={StyleSheet.absoluteFill}
            resizeMode="cover"
            paused={paused}
            onLoad={onVideoLoad}
            onEnd={onVideoEnd}
            onError={e => (onVideoError ? onVideoError(e) : logError('storyVideo', e))}
          />
        ) : (
          <Image source={{ uri: mediaUri }} style={StyleSheet.absoluteFill} resizeMode="cover" />
        ))}

      {/* Progress bars — only the currently-playing segment is Animated. */}
      <View style={[styles.progressRow, { paddingTop: insets.top + 8 }]}>
        {group.stories.map((_, i) => (
          <View key={i} style={styles.progressTrack}>
            {i < storyIdx || (i === storyIdx && progress === null) ? (
              <View style={[styles.progressFill, styles.progressFillFull]} />
            ) : i === storyIdx && progress !== null ? (
              <Animated.View
                style={[
                  styles.progressFill,
                  {
                    width: progress.interpolate({
                      inputRange: [0, 1],
                      outputRange: ['0%', '100%'],
                    }),
                  },
                ]}
              />
            ) : null}
          </View>
        ))}
      </View>

      <View style={styles.header}>
        <Avatar
          name={group.username}
          size={32}
          background={colors.surfaceMuted}
          color={colors.text}
        />
        <Text style={styles.headerName}>{group.username}</Text>
        <Text style={styles.headerTime}>{timeAgo(slide.sentAt)}</Text>
        <TouchableOpacity onPress={onClose} disabled={!onClose} style={styles.closeBtn}>
          <CloseIcon size={22} color={colors.text} />
        </TouchableOpacity>
      </View>

      <View style={styles.content}>
        {mediaLoading && <ActivityIndicator color={colors.text} size="large" />}
        {!mediaLoading && !mediaFailed && !mediaUri && text !== '' && (
          <Text style={styles.contentText}>{text}</Text>
        )}
      </View>

      {mediaUri && text !== '' ? (
        captionMeta ? (
          <CaptionView meta={captionMeta} text={text} width={W} height={H} />
        ) : (
          <Text style={[styles.captionOverlay, { bottom: insets.bottom + 48 }]}>{text}</Text>
        )
      ) : null}
    </Animated.View>
  );
}

/** Full-screen viewer for live stories (`mode: 'stories'`) and view-once pix (`mode: 'pix'`). */
export function MediaViewerScreen({ route, navigation }: RootStackScreenProps<'MediaViewer'>) {
  const params = route.params;
  const markViewed = params.mode === 'pix';
  const identity = useIdentity();
  const allStories = useStories();
  const allMessages = useMessages();

  const { groups, initialGroupIdx } = useMemo(
    () =>
      params.mode === 'pix'
        ? pixViewerGroups(
            allMessages,
            params.userId,
            params.username,
            params.entryIds,
            identity.friends,
          )
        : storyViewerGroups(allStories, identity, params.initialUserId),
    [params, allStories, allMessages, identity],
  );

  const [cursor, setCursor] = useState<ViewerCursor | null>(() =>
    initialViewerCursor(groups, initialGroupIdx),
  );
  const [appActive, setAppActive] = useState(() => AppState.currentState === 'active');
  const [transition, setTransition] = useState<Transition | null>(null);
  const [retryNonce, setRetryNonce] = useState(0);
  const [loadedVideoSlideId, setLoadedVideoSlideId] = useState<string | null>(null);
  const [playbackState, dispatchPlayback] = useReducer(playbackReducer, null);
  const { width: W } = useWindowDimensions();
  const progress = useRef(new Animated.Value(0)).current;
  const progressFraction = useRef(0);
  const progressSlideId = useRef<string | undefined>(undefined);
  const cube = useRef(new Animated.Value(0)).current;
  const mediaUris = useRef(new Map<string, string>()).current;

  const resolved = useMemo(() => resolveViewerCursor(cursor, groups), [cursor, groups]);
  const group = resolved?.group;
  const slide = resolved?.slide;
  const groupIdx = resolved?.groupIdx ?? -1;
  const storyIdx = resolved?.storyIdx ?? -1;

  const pauseReasons = useMemo<readonly PauseReason[]>(() => {
    const reasons: PauseReason[] = [];
    if (!appActive) reasons.push('background');
    if (transition !== null) reasons.push('transition');
    return reasons;
  }, [appActive, transition]);
  const pauseReasonsRef = useRef(pauseReasons);
  pauseReasonsRef.current = pauseReasons;

  // Media is downloaded and cached by the id of the entry that carries it.
  const mediaEntryId = slide?.attachment ? slide.id : undefined;
  const attMediaType = slide?.attachment?.mediaType;
  const attachment = useMemo(
    () =>
      mediaEntryId !== undefined && attMediaType !== undefined
        ? { entryId: mediaEntryId, mediaType: attMediaType }
        : null,
    [mediaEntryId, attMediaType],
  );

  const cachedUri = attachment ? (mediaUris.get(attachment.entryId) ?? null) : null;
  const playback: SlidePlaybackState | null = slide
    ? playbackState && playbackState.slideId === slide.id
      ? playbackState
      : initSlidePlayback(slide, cachedUri, pauseReasons)
    : null;

  const slideId = slide?.id;
  const slideRef = useRef(slide);
  slideRef.current = slide;

  useEffect(() => {
    setLoadedVideoSlideId(null);
    const current = slideRef.current;
    if (!current || slideId === undefined) return;
    const uri = current.attachment ? (mediaUris.get(current.id) ?? null) : null;
    dispatchPlayback({
      type: 'reset',
      slide: current,
      cachedUri: uri,
      pauseReasons: pauseReasonsRef.current,
    });
  }, [slideId, mediaUris]);

  useEffect(() => {
    if (!resolved) {
      navigation.goBack();
      return;
    }
    if (
      !cursor ||
      cursor.groupId !== resolved.cursor.groupId ||
      cursor.slideId !== resolved.cursor.slideId
    ) {
      setCursor(resolved.cursor);
    }
  }, [resolved, cursor, navigation]);

  useEffect(() => {
    const sub = AppState.addEventListener('change', nextState => {
      const active = nextState === 'active';
      setAppActive(active);
      dispatchPlayback({
        type: 'event',
        event: active
          ? { type: 'resume', reason: 'background' }
          : { type: 'pause', reason: 'background' },
      });
    });
    return () => sub.remove();
  }, []);

  const viewedIds = useRef(new Set<string>());
  // Slides whose media (if any) has loaded and been put on screen. A view-once
  // pix is only marked seen once it is in here, so a download that fails or
  // is still loading never spends it.
  const displayedIds = useRef(new Set<string>());
  const markCurrentViewed = useCallback(() => {
    if (!slide || !markViewed || viewedIds.current.has(slide.id)) return;
    if (!displayedIds.current.has(slide.id)) return;
    viewedIds.current.add(slide.id);
    markSeen(slide.id).catch(e => logError('seen.pix:' + slide.id, e));
  }, [markViewed, slide]);

  useEffect(
    () => navigation.addListener('beforeRemove', markCurrentViewed),
    [navigation, markCurrentViewed],
  );

  const mediaUri = playback?.mediaUri ?? null;

  const turnTo = useCallback(
    (nextCursor: ViewerCursor, direction: 1 | -1) => {
      if (!group) return;
      setTransition({ outgoing: { group, storyIdx, mediaUri }, direction });
      dispatchPlayback({ type: 'event', event: { type: 'pause', reason: 'transition' } });
      setCursor(nextCursor);
      cube.setValue(0);
      Animated.timing(cube, {
        toValue: 1,
        duration: CUBE_MS,
        easing: Easing.out(Easing.cubic),
        useNativeDriver: true,
      }).start(() => {
        setTransition(null);
        dispatchPlayback({ type: 'event', event: { type: 'resume', reason: 'transition' } });
      });
    },
    [group, storyIdx, mediaUri, cube],
  );

  const applyStep = useCallback(
    (action: 'advance' | 'rewind') => {
      if (!resolved || transition) return;
      if (action === 'advance') markCurrentViewed();
      const step = stepViewer(resolved.cursor, groups, action, markViewed);
      switch (step.kind) {
        case 'stay':
          return;
        case 'step':
          setCursor(step.cursor);
          return;
        case 'turnCube':
          turnTo(step.cursor, step.direction);
          return;
        case 'close':
          navigation.goBack();
          return;
      }
    },
    [resolved, transition, markCurrentViewed, groups, markViewed, turnTo, navigation],
  );

  const advance = useCallback(() => applyStep('advance'), [applyStep]);
  const rewind = useCallback(() => applyStep('rewind'), [applyStep]);

  const needsDownload = playback?.status === 'loading' && attachment !== null;
  const downloadEntryId = needsDownload ? attachment.entryId : undefined;

  useEffect(() => {
    if (downloadEntryId === undefined) return;
    let cancelled = false;
    (async () => {
      try {
        const uri = await loadAttachmentUri(downloadEntryId, mediaUris);
        if (!cancelled) {
          dispatchPlayback({
            type: 'event',
            slideId: downloadEntryId,
            event: { type: 'mediaLoaded', uri },
          });
        }
      } catch (e) {
        logError('storyMedia.load', e);
        if (!cancelled) {
          dispatchPlayback({
            type: 'event',
            slideId: downloadEntryId,
            event: { type: 'mediaFailed', error: errorMessage(e) },
          });
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [downloadEntryId, retryNonce, mediaUris]);

  useEffect(() => {
    if (groupIdx < 0) return;
    const candidates = [
      group?.stories[storyIdx + 1],
      groups[groupIdx + 1]?.stories[0],
      groups[groupIdx - 1]?.stories[0],
    ];
    for (const candidate of candidates) {
      if (candidate?.attachment && !mediaUris.has(candidate.id)) {
        loadAttachmentUri(candidate.id, mediaUris).catch(e => logError('storyMedia.prefetch', e));
      }
    }
  }, [group, storyIdx, groups, groupIdx, mediaUris]);

  const retryMedia = useCallback(() => {
    if (slideId === undefined) return;
    mediaUris.delete(slideId);
    progressFraction.current = 0;
    progress.setValue(0);
    setLoadedVideoSlideId(null);
    setRetryNonce(n => n + 1);
    dispatchPlayback({ type: 'event', slideId, event: { type: 'retry' } });
  }, [slideId, mediaUris, progress]);

  const isVideo = attachment?.mediaType === 'video';
  const displayed = playback !== null && isSlideDisplayed(playback);
  const videoReady = !isVideo || loadedVideoSlideId === slideId;

  const onVideoLoad = useCallback(
    (data: OnLoadData) => {
      if (slideId === undefined) return;
      setLoadedVideoSlideId(slideId);
      if (displayed) displayedIds.current.add(slideId);
      dispatchPlayback({
        type: 'event',
        slideId,
        event: { type: 'durationResolved', durationSeconds: data.duration },
      });
    },
    [slideId, displayed],
  );

  const onVideoError = useCallback(
    (e: unknown) => {
      logError('storyVideo', e);
      if (slideId === undefined) return;
      setLoadedVideoSlideId(prev => (prev === slideId ? null : prev));
      dispatchPlayback({
        type: 'event',
        slideId,
        event: { type: 'mediaFailed', error: 'Could not play video' },
      });
    },
    [slideId],
  );

  useEffect(() => {
    if (displayed && videoReady && slideId !== undefined) {
      displayedIds.current.add(slideId);
    }
  }, [displayed, videoReady, slideId]);

  const playbackStatus = playback?.status;
  const playbackDurationMs = playback?.durationMs ?? 0;

  useEffect(() => {
    if (progressSlideId.current !== slideId) {
      progressSlideId.current = slideId;
      progressFraction.current = 0;
      progress.setValue(0);
    }
    if (playbackStatus !== 'playing' || slideId === undefined) return;
    const capturedSlideId = slideId;
    const remaining = Math.max(0, 1 - progressFraction.current);
    const remainingMs = Math.max(1, Math.round(playbackDurationMs * remaining));
    const anim = Animated.timing(progress, {
      toValue: 1,
      duration: remainingMs,
      easing: Easing.linear,
      useNativeDriver: false,
    });
    anim.start(({ finished }) => {
      if (finished && !isVideo) advance();
    });
    return () => {
      progress.stopAnimation(value => {
        if (progressSlideId.current === capturedSlideId) {
          progressFraction.current = value;
        }
      });
    };
  }, [slideId, playbackStatus, playbackDurationMs, isVideo, advance, progress]);

  if (!group || !slide || !playback) return <View style={styles.container} />;

  const incomingTransform = transition
    ? {
        transform: cubeFace(
          W,
          cube.interpolate({
            inputRange: [0, 1],
            outputRange: [transition.direction === 1 ? '90deg' : '-90deg', '0deg'],
          }),
        ),
      }
    : undefined;
  const outgoingTransform = transition
    ? {
        transform: cubeFace(
          W,
          cube.interpolate({
            inputRange: [0, 1],
            outputRange: ['0deg', transition.direction === 1 ? '-90deg' : '90deg'],
          }),
        ),
      }
    : undefined;

  return (
    <View style={styles.container}>
      {transition && (
        <ViewerFace
          group={transition.outgoing.group}
          storyIdx={transition.outgoing.storyIdx}
          mediaUri={transition.outgoing.mediaUri}
          mediaLoading={false}
          mediaFailed={false}
          progress={null}
          paused={true}
          style={outgoingTransform}
        />
      )}
      <ViewerFace
        group={group}
        storyIdx={storyIdx}
        mediaUri={playback.mediaUri}
        mediaLoading={playback.status === 'loading'}
        mediaFailed={playback.status === 'failed'}
        progress={progress}
        paused={playback.status !== 'playing'}
        onVideoLoad={onVideoLoad}
        onVideoEnd={advance}
        onVideoError={onVideoError}
        onClose={() => navigation.goBack()}
        style={incomingTransform}
      />

      <View style={styles.tapZones}>
        <TouchableOpacity style={styles.tapLeft} onPress={rewind} activeOpacity={1} />
        <TouchableOpacity style={styles.tapRight} onPress={advance} activeOpacity={1} />
      </View>

      {playback.status === 'failed' && (
        <View style={styles.errorOverlay} pointerEvents="box-none">
          <Text style={styles.unavailableText}>Couldn’t load media</Text>
          <TouchableOpacity
            style={styles.retryBtn}
            onPress={retryMedia}
            accessibilityRole="button"
            accessibilityLabel="Retry loading media"
          >
            <Text style={styles.retryText}>Retry</Text>
          </TouchableOpacity>
        </View>
      )}
    </View>
  );
}

const styles = StyleSheet.create({
  container: { flex: 1, backgroundColor: '#000', overflow: 'hidden' },
  face: { position: 'absolute', top: 0, left: 0, right: 0, bottom: 0, backgroundColor: '#000' },
  progressRow: { flexDirection: 'row', paddingHorizontal: 8, gap: 4 },
  progressTrack: {
    flex: 1,
    height: 2,
    backgroundColor: 'rgba(255,255,255,0.3)',
    borderRadius: 1,
    overflow: 'hidden',
  },
  progressFill: { height: '100%', backgroundColor: '#fff', borderRadius: 1 },
  progressFillFull: { width: '100%' },
  header: { flexDirection: 'row', alignItems: 'center', padding: 12, gap: 8 },
  headerName: { color: '#fff', fontWeight: '600', fontSize: 15, flex: 1 },
  headerTime: { color: colors.textSecondary, fontSize: 13 },
  closeBtn: { padding: 8 },
  content: { flex: 1, justifyContent: 'center', alignItems: 'center', padding: 32 },
  contentText: { color: '#fff', fontSize: 24, fontWeight: '600', textAlign: 'center' },
  unavailableText: { color: colors.textSecondary, fontSize: 16, textAlign: 'center' },
  errorOverlay: {
    ...StyleSheet.absoluteFill,
    justifyContent: 'center',
    alignItems: 'center',
    padding: 32,
    gap: 16,
  },
  retryBtn: {
    paddingHorizontal: 20,
    paddingVertical: 10,
    borderRadius: 20,
    backgroundColor: 'rgba(255,255,255,0.18)',
  },
  retryText: { color: '#fff', fontSize: 15, fontWeight: '600' },
  captionOverlay: {
    color: '#fff',
    fontSize: 18,
    fontWeight: '600',
    textAlign: 'center',
    backgroundColor: 'rgba(0,0,0,0.5)',
    paddingHorizontal: 16,
    paddingVertical: 8,
    borderRadius: 12,
    position: 'absolute',
    left: 16,
    right: 16,
  },
  tapZones: { ...StyleSheet.absoluteFill, flexDirection: 'row', top: 100 },
  tapLeft: { flex: 1 },
  tapRight: { flex: 2 },
});
