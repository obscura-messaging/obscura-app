import React, { useMemo } from 'react';
import {
  ActivityIndicator,
  Animated,
  Image,
  StyleSheet,
  Text,
  TouchableOpacity,
  View,
  useWindowDimensions,
} from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import Video, { type OnLoadData } from 'react-native-video';
import type { ViewerGroup, ViewerSlide } from '../domain/viewer';
import { useTheme, type Theme } from '../theme';
import { timeAgo } from '../utils/format';
import { logError } from '../utils/log';
import { Avatar } from './Avatar';
import { CaptionView } from './Caption';
import { CloseIcon } from './icons';

export interface ViewerFaceProps {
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

export function ViewerFace({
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
  const theme = useTheme();
  const styles = useMemo(() => createStyles(theme), [theme]);
  const { width: W, height: H } = useWindowDimensions();
  const insets = useSafeAreaInsets();
  const slide = group.stories[storyIdx];
  const isVideo = slide.mediaType === 'video';
  const { text, captionMeta } = slide;

  return (
    <Animated.View style={[styles.face, style]}>
      {mediaUri &&
        (isVideo ? (
          <Video
            key={mediaUri}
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
      <View style={[styles.progressRow, { paddingTop: insets.top + theme.spacing.sm }]}>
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
          background={theme.colors.surfaceMuted}
          color={theme.colors.text}
        />
        <Text style={styles.headerName}>{group.username}</Text>
        <Text style={styles.headerTime}>{timeAgo(slide.sentAt)}</Text>
        <TouchableOpacity onPress={onClose} disabled={!onClose} style={styles.closeBtn}>
          <CloseIcon size={22} color={theme.colors.text} />
        </TouchableOpacity>
      </View>

      <View style={styles.content}>
        {mediaLoading && <ActivityIndicator color={theme.colors.text} size="large" />}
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

export interface ViewerErrorOverlayProps {
  onRetry: () => void;
}

/** Retry overlay rendered above viewer tap zones when the active slide's media fails to load. */
export function ViewerErrorOverlay({ onRetry }: ViewerErrorOverlayProps) {
  const theme = useTheme();
  const styles = useMemo(() => createStyles(theme), [theme]);

  return (
    <View style={styles.errorOverlay} pointerEvents="box-none">
      <Text style={styles.unavailableText}>Couldn’t load media</Text>
      <TouchableOpacity
        style={styles.retryBtn}
        onPress={onRetry}
        accessibilityRole="button"
        accessibilityLabel="Retry loading media"
      >
        <Text style={styles.retryText}>Retry</Text>
      </TouchableOpacity>
    </View>
  );
}

function createStyles({ colors, spacing, radius }: Theme) {
  return StyleSheet.create({
    face: {
      position: 'absolute',
      top: 0,
      left: 0,
      right: 0,
      bottom: 0,
      backgroundColor: colors.bg,
    },
    progressRow: { flexDirection: 'row', paddingHorizontal: spacing.sm, gap: spacing.xs },
    progressTrack: {
      flex: 1,
      height: 2,
      backgroundColor: 'rgba(255,255,255,0.3)',
      borderRadius: 1,
      overflow: 'hidden',
    },
    progressFill: { height: '100%', backgroundColor: colors.text, borderRadius: 1 },
    progressFillFull: { width: '100%' },
    header: { flexDirection: 'row', alignItems: 'center', padding: spacing.md, gap: spacing.sm },
    headerName: { color: colors.text, fontWeight: '600', fontSize: 15, flex: 1 },
    headerTime: { color: colors.textSecondary, fontSize: 13 },
    closeBtn: { padding: spacing.sm },
    content: { flex: 1, justifyContent: 'center', alignItems: 'center', padding: spacing.xxl },
    contentText: { color: colors.text, fontSize: 24, fontWeight: '600', textAlign: 'center' },
    unavailableText: { color: colors.textSecondary, fontSize: 16, textAlign: 'center' },
    errorOverlay: {
      ...StyleSheet.absoluteFill,
      justifyContent: 'center',
      alignItems: 'center',
      padding: spacing.xxl,
      gap: spacing.lg,
    },
    retryBtn: {
      paddingHorizontal: 20,
      paddingVertical: 10,
      borderRadius: radius.lg,
      backgroundColor: 'rgba(255,255,255,0.18)',
    },
    retryText: { color: colors.text, fontSize: 15, fontWeight: '600' },
    captionOverlay: {
      color: colors.text,
      fontSize: 18,
      fontWeight: '600',
      textAlign: 'center',
      backgroundColor: 'rgba(0,0,0,0.5)',
      paddingHorizontal: spacing.lg,
      paddingVertical: spacing.sm,
      borderRadius: radius.md,
      position: 'absolute',
      left: spacing.lg,
      right: spacing.lg,
    },
  });
}
