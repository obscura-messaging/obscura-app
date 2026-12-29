import React, { useState, useEffect, useCallback, useRef, useMemo } from 'react';
import { View, TouchableOpacity, StyleSheet, Animated, Easing, PanResponder } from 'react-native';
import { ViewerErrorOverlay, ViewerFace } from '../components/ViewerFace';
import { useCubeTransition } from '../components/useCubeTransition';
import { useViewerMedia } from '../components/useViewerMedia';
import {
  initialViewerCursor,
  pixViewerGroups,
  resolveViewerCursor,
  stepViewer,
  storyViewerGroups,
  type ViewerCursor,
} from '../domain/viewer';
import { markSeen } from '../state/chat';
import { useIdentity, useMessages, useStories } from '../state/store';
import { logError } from '../utils/log';
import type { RootStackScreenProps } from '../navigation/types';
import { useTheme } from '../theme';

/** Full-screen viewer for live stories (`mode: 'stories'`) and view-once pix (`mode: 'pix'`). */
export function MediaViewerScreen({ route, navigation }: RootStackScreenProps<'MediaViewer'>) {
  const { colors } = useTheme();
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
  const progress = useRef(new Animated.Value(0)).current;
  const progressFraction = useRef(0);
  const progressSlideId = useRef<string | undefined>(undefined);

  const viewedIds = useRef(new Set<string>());
  // Slides whose media (if any) has loaded and been put on screen. A view-once
  // pix is only marked seen once it is in here, so a download that fails or
  // is still loading never spends it.
  const displayedIds = useRef(new Set<string>());
  const markSlideDisplayed = useCallback((id: string) => {
    displayedIds.current.add(id);
  }, []);

  const { transition, startTransition, incomingTransform, outgoingTransform } = useCubeTransition();

  const resolved = useMemo(() => resolveViewerCursor(cursor, groups), [cursor, groups]);
  const group = resolved?.group;
  const slide = resolved?.slide;
  const groupIdx = resolved?.groupIdx ?? -1;
  const storyIdx = resolved?.storyIdx ?? -1;
  const slideId = slide?.id;

  const {
    isVideo,
    playback,
    onVideoLoad,
    onVideoError,
    pauseTransition,
    resumeTransition,
    retryDownload,
  } = useViewerMedia({
    slide,
    group,
    storyIdx,
    groups,
    groupIdx,
    transitioning: transition !== null,
    onSlideDisplayed: markSlideDisplayed,
  });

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
      pauseTransition();
      setCursor(nextCursor);
      startTransition({ group, storyIdx, mediaUri }, direction, resumeTransition);
    },
    [group, storyIdx, mediaUri, pauseTransition, resumeTransition, startTransition],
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

  const retryMedia = useCallback(() => {
    if (slideId === undefined) return;
    progressFraction.current = 0;
    progress.setValue(0);
    retryDownload();
  }, [slideId, progress, retryDownload]);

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

  const dismissY = useRef(new Animated.Value(0)).current;
  const dismissScale = useMemo(
    () =>
      dismissY.interpolate({
        inputRange: [0, 300],
        outputRange: [1, 0.92],
        extrapolate: 'clamp',
      }),
    [dismissY],
  );

  const dismissResponder = useMemo(() => {
    const isDownwardDrag = (_e: unknown, gs: { dx: number; dy: number }) =>
      gs.dy > 12 && gs.dy > Math.abs(gs.dx) * 1.5;
    const springBack = () => {
      Animated.spring(dismissY, {
        toValue: 0,
        useNativeDriver: true,
      }).start();
    };
    return PanResponder.create({
      onStartShouldSetPanResponder: () => false,
      onMoveShouldSetPanResponder: isDownwardDrag,
      onMoveShouldSetPanResponderCapture: isDownwardDrag,
      onPanResponderMove: (_e, gs) => {
        dismissY.setValue(Math.max(0, gs.dy));
      },
      onPanResponderRelease: (_e, gs) => {
        if (gs.dy > 120 || gs.vy > 0.8) {
          navigation.goBack();
        } else {
          springBack();
        }
      },
      onPanResponderTerminate: springBack,
    });
  }, [dismissY, navigation]);

  const containerStyle = [styles.container, { backgroundColor: colors.bg }];
  if (!group || !slide || !playback) return <View style={containerStyle} />;

  return (
    <View style={containerStyle} {...dismissResponder.panHandlers}>
      <Animated.View
        style={[
          styles.viewerContent,
          { transform: [{ translateY: dismissY }, { scale: dismissScale }] },
        ]}
      >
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

        {playback.status === 'failed' && <ViewerErrorOverlay onRetry={retryMedia} />}
      </Animated.View>
    </View>
  );
}

const styles = StyleSheet.create({
  container: { flex: 1, overflow: 'hidden' },
  viewerContent: { flex: 1 },
  tapZones: { ...StyleSheet.absoluteFill, flexDirection: 'row', top: 100 },
  tapLeft: { flex: 1 },
  tapRight: { flex: 2 },
});
