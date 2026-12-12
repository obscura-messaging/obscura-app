import React, { useState, useEffect, useCallback, useRef, useMemo } from 'react';
import {
  View,
  Text,
  TouchableOpacity,
  StyleSheet,
  Animated,
  Easing,
  Image,
  ActivityIndicator,
  useWindowDimensions,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import Video from 'react-native-video';
import { CaptionView } from '../components/Caption';
import { CloseIcon } from '../components/icons';
import { Avatar } from '../components/Avatar';
import {
  displayMs,
  pixViewerGroups,
  stepViewer,
  storyViewerGroups,
  type StoryGroup,
  type ViewerSlide,
} from '../domain/viewer';
import { loadAttachmentUri } from '../state/sendMedia';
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

/** A group's story as it was when the cube started turning. */
interface Face {
  group: StoryGroup<ViewerSlide>;
  storyIdx: number;
  mediaUri: string | null;
}
interface Transition {
  outgoing: Face;
  direction: 1 | -1;
}

interface StoryFaceProps {
  group: StoryGroup<ViewerSlide>;
  storyIdx: number;
  mediaUri: string | null;
  mediaLoading: boolean;
  /** The playing segment's progress, or null to draw it finished (a face that is turning away). */
  progress: Animated.Value | null;
  paused: boolean;
  onVideoEnd?: () => void;
  onClose?: () => void;
  style?: React.ComponentProps<typeof Animated.View>['style'];
}

function StoryFace({
  group,
  storyIdx,
  mediaUri,
  mediaLoading,
  progress,
  paused,
  onVideoEnd,
  onClose,
  style,
}: StoryFaceProps) {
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
            onEnd={onVideoEnd}
            onError={e => logError('storyVideo', e)}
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
        {!mediaUri && text !== '' && <Text style={styles.contentText}>{text}</Text>}
        {!mediaLoading && !mediaUri && text === '' && slide.attachment !== null && (
          <Text style={styles.unavailableText}>Media unavailable</Text>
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
export function StoryViewerScreen({ route, navigation }: RootStackScreenProps<'StoryViewer'>) {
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

  const [groupIdx, setGroupIdx] = useState(initialGroupIdx);
  const [storyIdx, setStoryIdx] = useState(0);
  const [loadedMedia, setLoadedMedia] = useState<{ id: string; uri: string } | null>(null);
  const [mediaLoading, setMediaLoading] = useState(false);
  const [transition, setTransition] = useState<Transition | null>(null);
  const { width: W } = useWindowDimensions();
  const progress = useRef(new Animated.Value(0)).current;
  const cube = useRef(new Animated.Value(0)).current;
  const mediaUris = useRef(new Map<string, string>()).current;

  const group = groups[groupIdx];
  const slide = group?.stories[storyIdx];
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
  const mediaUri = attachment
    ? loadedMedia?.id === attachment.entryId
      ? loadedMedia.uri
      : (mediaUris.get(attachment.entryId) ?? null)
    : null;

  useEffect(() => {
    if (!group || !slide) navigation.goBack();
  }, [group, slide, navigation]);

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

  const turnTo = useCallback(
    (nextGroupIdx: number, direction: 1 | -1) => {
      if (!group) return;
      setTransition({ outgoing: { group, storyIdx, mediaUri }, direction });
      setGroupIdx(nextGroupIdx);
      setStoryIdx(0);
      cube.setValue(0);
      Animated.timing(cube, {
        toValue: 1,
        duration: CUBE_MS,
        easing: Easing.out(Easing.cubic),
        useNativeDriver: true,
      }).start(() => setTransition(null));
    },
    [group, storyIdx, mediaUri, cube],
  );

  const groupLengths = useMemo(() => groups.map(g => g.stories.length), [groups]);

  const applyStep = useCallback(
    (action: 'advance' | 'rewind') => {
      if (!group || transition) return;
      if (action === 'advance') markCurrentViewed();
      const step = stepViewer({ groupIdx, storyIdx }, groupLengths, action, markViewed);
      switch (step.kind) {
        case 'stay':
          return;
        case 'step':
          setGroupIdx(step.cursor.groupIdx);
          setStoryIdx(step.cursor.storyIdx);
          return;
        case 'turnCube':
          turnTo(step.cursor.groupIdx, step.direction);
          return;
        case 'close':
          navigation.goBack();
          return;
      }
    },
    [
      group,
      transition,
      markCurrentViewed,
      groupIdx,
      storyIdx,
      groupLengths,
      markViewed,
      turnTo,
      navigation,
    ],
  );

  const advance = useCallback(() => applyStep('advance'), [applyStep]);
  const rewind = useCallback(() => applyStep('rewind'), [applyStep]);

  useEffect(() => {
    if (!attachment || mediaUris.has(attachment.entryId)) {
      setMediaLoading(false);
      return;
    }
    let cancelled = false;
    setMediaLoading(true);
    (async () => {
      try {
        const uri = await loadAttachmentUri(attachment.entryId, mediaUris);
        if (!cancelled) setLoadedMedia({ id: attachment.entryId, uri });
      } catch (e) {
        logError('storyMedia.load', e);
      } finally {
        if (!cancelled) setMediaLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [attachment, mediaUris]);

  useEffect(() => {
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

  const hasMedia = attachment !== null;
  const isVideo = attachment?.mediaType === 'video';
  const durationMs = displayMs(slide?.displayDuration);
  const readyToPlay = (!hasMedia || (!!mediaUri && !mediaLoading)) && !transition;

  const slideId = slide?.id;
  useEffect(() => {
    if (readyToPlay && slideId !== undefined) displayedIds.current.add(slideId);
  }, [readyToPlay, slideId]);

  useEffect(() => {
    progress.setValue(0);
    if (!readyToPlay) return;
    if (isVideo) {
      const anim = Animated.timing(progress, {
        toValue: 1,
        duration: 15000,
        easing: Easing.linear,
        useNativeDriver: false,
      });
      anim.start();
      return () => anim.stop();
    }
    const anim = Animated.timing(progress, {
      toValue: 1,
      duration: durationMs,
      easing: Easing.linear,
      useNativeDriver: false,
    });
    anim.start(({ finished }) => {
      if (finished) advance();
    });
    return () => anim.stop();
  }, [groupIdx, storyIdx, readyToPlay, isVideo, durationMs, advance, progress]);

  if (!group || !slide) return <View style={styles.container} />;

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
        <StoryFace
          group={transition.outgoing.group}
          storyIdx={transition.outgoing.storyIdx}
          mediaUri={transition.outgoing.mediaUri}
          mediaLoading={false}
          progress={null}
          paused={true}
          style={outgoingTransform}
        />
      )}
      <StoryFace
        group={group}
        storyIdx={storyIdx}
        mediaUri={mediaUri}
        mediaLoading={mediaLoading}
        progress={progress}
        paused={!readyToPlay}
        onVideoEnd={advance}
        onClose={() => navigation.goBack()}
        style={incomingTransform}
      />

      <View style={styles.tapZones}>
        <TouchableOpacity style={styles.tapLeft} onPress={rewind} activeOpacity={1} />
        <TouchableOpacity style={styles.tapRight} onPress={advance} activeOpacity={1} />
      </View>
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
