import { useEffect } from 'react';
import { X } from 'lucide-react';
import type { ImageInput } from '../api';

/** One image staged in the composer before sending. */
export interface PendingImage {
  id: string;
  media_type: string;
  data_base64: string;
  previewUrl: string;
  filename: string;
}

/** Reads a `File` into a staged composer attachment (data URL + inline bytes). */
export function fileToImageAttachment(file: File): Promise<PendingImage> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(reader.error ?? new Error('Could not read image'));
    reader.onload = () => {
      const dataUrl = String(reader.result ?? '');
      const match = /^data:([^;,]+);base64,(.*)$/s.exec(dataUrl);
      const mediaType = match?.[1] || file.type || 'image/png';
      const dataBase64 = match?.[2] || '';
      resolve({
        id: typeof crypto !== 'undefined' && 'randomUUID' in crypto ? crypto.randomUUID() : `img-${Date.now()}-${Math.random().toString(36).slice(2)}`,
        media_type: mediaType,
        data_base64: dataBase64,
        previewUrl: dataUrl,
        filename: file.name || 'pasted-image.png',
      });
    };
    reader.readAsDataURL(file);
  });
}

/** Extracts image files from a paste's clipboard items, when any are present. */
export function imageFilesFromClipboard(data: DataTransfer | null): File[] {
  if (!data) return [];
  const files: File[] = [];
  const items = data.items;
  if (items && items.length > 0) {
    for (const item of Array.from(items)) {
      if (item.kind === 'file' && item.type.startsWith('image/')) {
        const file = item.getAsFile();
        if (file) files.push(file);
      }
    }
  }
  if (files.length === 0) {
    for (const file of Array.from(data.files ?? [])) {
      if (file.type.startsWith('image/')) files.push(file);
    }
  }
  return files;
}

/** Extracts image files from a drop's `DataTransfer`. */
export function imageFilesFromDrop(data: DataTransfer | null): File[] {
  if (!data) return [];
  const files = Array.from(data.files ?? []).filter((f) => f.type.startsWith('image/'));
  if (files.length > 0) return files;
  const fromItems: File[] = [];
  const items = data.items;
  if (items && items.length > 0) {
    for (const item of Array.from(items)) {
      if (item.kind === 'file' && item.type.startsWith('image/')) {
        const file = item.getAsFile();
        if (file) fromFiles(fromItems, file);
      }
    }
  }
  return fromItems;
}
function fromFiles(list: File[], file: File) {
  list.push(file);
}

/** Whether a drag event carries image files. */
export function dragHasImages(e: React.DragEvent): boolean {
  const types = Array.from(e.dataTransfer?.types ?? []);
  if (types.includes('Files')) return true;
  return types.some((t) => t.startsWith('image/'));
}

export function pendingToInput(images: PendingImage[]): ImageInput[] {
  return images.map((img) => ({
    data_base64: img.data_base64,
    media_type: img.media_type,
    filename: img.filename,
  }));
}

export function ImageAttachmentStrip({
  images,
  onRemove,
}: {
  images: PendingImage[];
  onRemove: (id: string) => void;
}) {
  if (images.length === 0) return null;
  return (
    <div
      style={{
        display: 'flex',
        flexWrap: 'wrap',
        gap: 8,
        padding: '2px 2px 8px',
      }}
    >
      {images.map((img) => (
        <div
          key={img.id}
          title={img.filename}
          style={{
            position: 'relative',
            width: 58,
            height: 58,
            borderRadius: 10,
            overflow: 'hidden',
            border: '1px solid var(--border-color)',
            background: 'var(--surface-bg)',
            flexShrink: 0,
          }}
        >
          <img
            src={img.previewUrl}
            alt={img.filename}
            style={{ width: '100%', height: '100%', objectFit: 'cover', display: 'block' }}
          />
          <button
            type="button"
            onClick={() => onRemove(img.id)}
            title="Remove image"
            aria-label="Remove image"
            style={{
              position: 'absolute',
              top: 2,
              right: 2,
              width: 17,
              height: 17,
              borderRadius: '50%',
              border: 'none',
              background: 'rgba(0,0,0,0.62)',
              color: '#fff',
              display: 'grid',
              placeItems: 'center',
              cursor: 'pointer',
              padding: 0,
              opacity: 0.86,
            }}
          >
            <X size={10} />
          </button>
        </div>
      ))}
    </div>
  );
}

/** Full-size image viewer shared by chat bubbles and bot threads. */
export function ImageLightbox({
  src,
  alt,
  caption,
  onClose,
}: {
  src: string;
  alt?: string;
  caption?: string;
  onClose: () => void;
}) {
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [onClose]);

  return (
    <div
      role="dialog"
      aria-label={alt || 'Image preview'}
      onClick={onClose}
      style={{
        position: 'fixed',
        inset: 0,
        zIndex: 200,
        background: 'rgba(8, 10, 9, 0.72)',
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        padding: 24,
      }}
    >
      <div
        onClick={(e) => e.stopPropagation()}
        style={{
          position: 'relative',
          maxWidth: 'calc(100vw - 64px)',
          maxHeight: 'calc(100vh - 64px)',
          display: 'flex',
          flexDirection: 'column',
          alignItems: 'center',
          gap: 10,
          padding: 14,
          borderRadius: 16,
          background: 'var(--canvas-bg)',
          border: '1px solid var(--border-color)',
          boxShadow: 'var(--shadow-pop)',
        }}
      >
        <button
          type="button"
          className="zf-icon-btn"
          onClick={onClose}
          title="Close"
          aria-label="Close"
          style={{ position: 'absolute', top: 8, right: 8, background: 'var(--surface-bg)' }}
        >
          <X size={16} />
        </button>
        <img
          src={src}
          alt={alt || 'Attached image'}
          style={{
            maxWidth: 'calc(100vw - 100px)',
            maxHeight: 'calc(100vh - 140px)',
            objectFit: 'contain',
            borderRadius: 10,
            display: 'block',
            background: 'var(--surface-bg)',
          }}
        />
        {caption && (
          <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>{caption}</div>
        )}
      </div>
    </div>
  );
}

/** Row of clickable thumbnails rendered inside a user bubble. */
export function ImageThumbRow({
  images,
  onOpen,
  align = 'flex-end',
}: {
  images: Array<{ src: string; alt?: string }>;
  onOpen: (src: string, alt?: string) => void;
  align?: 'flex-end' | 'flex-start';
}) {
  if (images.length === 0) return null;
  return (
    <div
      style={{
        display: 'flex',
        flexWrap: 'wrap',
        gap: 6,
        justifyContent: align,
        marginBottom: 6,
      }}
    >
      {images.map((img, i) => (
        <button
          key={`${img.src.slice(0, 32)}-${i}`}
          type="button"
          onClick={() => onOpen(img.src, img.alt)}
          title={img.alt || 'View image'}
          style={{
            padding: 0,
            border: '1px solid var(--border-color)',
            borderRadius: 10,
            overflow: 'hidden',
            background: 'var(--surface-bg)',
            cursor: 'zoom-in',
            display: 'block',
            lineHeight: 0,
          }}
        >
          <img
            src={img.src}
            alt={img.alt || 'Attached image'}
            style={{ width: 96, height: 96, objectFit: 'cover', display: 'block' }}
          />
        </button>
      ))}
    </div>
  );
}
